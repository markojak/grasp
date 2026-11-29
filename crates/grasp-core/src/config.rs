use base64::Engine;
use directories::ProjectDirs;
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use thiserror::Error;
use url::Url;

pub const MAX_ALLOWED_CONCURRENCY: usize = 64;

pub const TYPESAFE_BASE_URL: &str = "https://api.typesafe.ai/v1";
pub const TYPESAFE_DEFAULT_MODEL: &str = "jev-latest";
pub const OPENROUTER_BASE_URL: &str = "https://openrouter.ai/api/v1";
pub const OPENROUTER_DEFAULT_MODEL: &str = "openai/gpt-4.1-mini";
pub const OPENAI_BASE_URL: &str = "https://api.openai.com/v1";
pub const OPENAI_DEFAULT_MODEL: &str = "gpt-4.1-mini";
pub const OLLAMA_DEFAULT_BASE_URL: &str = "http://127.0.0.1:11434/v1";
pub const LLAMA_CPP_DEFAULT_BASE_URL: &str = "http://127.0.0.1:8080/v1";
pub const VLLM_DEFAULT_BASE_URL: &str = "http://127.0.0.1:8000/v1";
pub const LOCAL_SYSTEMONE_DEFAULT_BASE_URL: &str = "http://127.0.0.1:8008";

#[derive(Debug, Error)]
#[non_exhaustive]
pub enum ConfigError {
    #[error("invalid configuration: {0}")]
    Invalid(String),
    #[error(
        "no credentials or endpoint configured; run `grasp auth` or set TYPESAFE_API_KEY, OPENROUTER_API_KEY, or GRASP_BASE_URL"
    )]
    MissingCredentials,
    #[error("unknown profile `{0}`")]
    UnknownProfile(String),
    #[error("credential helper command failed: {0}")]
    CredentialHelper(String),
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("TOML parse error: {0}")]
    TomlRead(#[from] toml::de::Error),
    #[error("TOML serialize error: {0}")]
    TomlWrite(#[from] toml::ser::Error),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum ProtocolKind {
    /// Native System One decision endpoint (`POST /v1/systemone` or custom `decision_path`).
    #[default]
    #[serde(rename = "systemone", alias = "system-one")]
    SystemOne,
    /// OpenAI-compatible Chat Completions endpoint (`POST /v1/chat/completions`).
    #[serde(rename = "openai-chat", alias = "open-ai-chat", alias = "openai")]
    OpenAiChat,
}

impl ProtocolKind {
    pub fn parse(raw: &str) -> Result<Self, ConfigError> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "systemone" | "system-one" | "typesafe" => Ok(Self::SystemOne),
            "openai-chat" | "openai" | "openrouter" | "chat" | "ollama" | "llama-cpp" | "vllm" => {
                Ok(Self::OpenAiChat)
            }
            other => Err(ConfigError::Invalid(format!(
                "unknown protocol `{other}`; expected `systemone` or `openai-chat`"
            ))),
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::SystemOne => "systemone",
            Self::OpenAiChat => "openai-chat",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ScoringMode {
    /// One batched structured JSON call per decision request (works on OpenRouter and local models).
    #[default]
    Json,
    /// Per-question single-token logprobs over a shared KV-cached state prefix.
    Logprobs,
}

impl ScoringMode {
    pub fn parse(raw: &str) -> Result<Self, ConfigError> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "json" | "structured" | "batch" => Ok(Self::Json),
            "logprobs" | "logprob" => Ok(Self::Logprobs),
            other => Err(ConfigError::Invalid(format!(
                "unknown scoring_mode `{other}`; expected `json` or `logprobs`"
            ))),
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Json => "json",
            Self::Logprobs => "logprobs",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AuthKind {
    #[default]
    Bearer,
    Basic,
    Header,
    None,
}

impl AuthKind {
    pub fn parse(raw: &str) -> Result<Self, ConfigError> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "bearer" => Ok(Self::Bearer),
            "basic" => Ok(Self::Basic),
            "header" | "api-key" => Ok(Self::Header),
            "none" => Ok(Self::None),
            other => Err(ConfigError::Invalid(format!(
                "unknown auth `{other}`; expected bearer|basic|header|none"
            ))),
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Bearer => "bearer",
            Self::Basic => "basic",
            Self::Header => "header",
            Self::None => "none",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RetrievalStrategy {
    Hierarchical,
    #[default]
    Hybrid,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PromptMode {
    #[default]
    Noul,
    ScoreChoice,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ProfileCalibration {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub code: Option<crate::calibrate::BetaCalibrator>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub docs: Option<crate::calibrate::BetaCalibrator>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub site_judge: Option<crate::calibrate::BetaCalibrator>,
}

impl ProfileCalibration {
    pub fn is_empty(&self) -> bool {
        self.code.is_none() && self.docs.is_none() && self.site_judge.is_none()
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(default)]
pub struct Thresholds {
    pub admit: f64,
    pub weak_ceiling: f64,
    pub source_display: f64,
    pub lead: f64,
}

impl Default for Thresholds {
    fn default() -> Self {
        Self {
            admit: 0.50,
            weak_ceiling: 0.60,
            source_display: 0.70,
            lead: 0.25,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ProfileConfig {
    pub protocol: ProtocolKind,
    pub base_url: String,
    pub model: String,
    /// Optional path template overriding the default decision endpoint (supports `{model}`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub decision_path: Option<String>,
    /// Optional path overriding the default health check endpoint.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub health_path: Option<String>,
    /// Optional identity/token-verification endpoint path (queried by `grasp doctor` and `grasp auth`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub whoami_path: Option<String>,
    pub auth: AuthKind,
    /// Custom header name when `auth = "header"` (defaults to `x-api-key`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub header_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub token: Option<String>,
    /// Environment variable name to read the token from (avoids storing raw secrets in TOML).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub token_env: Option<String>,
    /// External credential helper command whose trimmed stdout provides the token.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub token_cmd: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub username: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub password: Option<String>,
    /// Optional extra HTTP headers sent on every request (e.g. OpenRouter `HTTP-Referer`, `X-Title`).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub headers: BTreeMap<String, String>,
    /// Evaluation strategy when `protocol = "openai-chat"`.
    pub scoring_mode: ScoringMode,
    /// When true on OpenRouter-compatible gateways, sends `provider: { require_parameters: true }`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub require_parameters: bool,
    pub max_state_tokens: usize,
    pub max_branch_tokens: usize,
    pub max_concurrency: usize,
    pub requests_per_sec: f64,
    pub timeout_ms: u64,
    pub strategy: RetrievalStrategy,
    pub prompt_mode: PromptMode,
    pub thresholds: Thresholds,
    /// Optional per-domain Beta calibration overrides (`[profiles.<name>.calibration]`).
    #[serde(default, skip_serializing_if = "ProfileCalibration::is_empty")]
    pub calibration: ProfileCalibration,
}

impl Default for ProfileConfig {
    fn default() -> Self {
        Self {
            protocol: ProtocolKind::SystemOne,
            base_url: TYPESAFE_BASE_URL.to_string(),
            model: TYPESAFE_DEFAULT_MODEL.to_string(),
            decision_path: None,
            health_path: None,
            whoami_path: None,
            auth: AuthKind::Bearer,
            header_name: None,
            token: None,
            token_env: None,
            token_cmd: None,
            username: None,
            password: None,
            headers: BTreeMap::new(),
            scoring_mode: ScoringMode::Json,
            require_parameters: false,
            max_state_tokens: 6_800,
            max_branch_tokens: 1_200,
            max_concurrency: 8,
            requests_per_sec: 20.0,
            timeout_ms: 60_000,
            strategy: RetrievalStrategy::Hybrid,
            prompt_mode: PromptMode::Noul,
            thresholds: Thresholds::default(),
            calibration: ProfileCalibration::default(),
        }
    }
}

impl ProfileConfig {
    pub fn typesafe_default(model: String, token: Option<String>, token_env: Option<String>) -> Self {
        Self {
            protocol: ProtocolKind::SystemOne,
            base_url: TYPESAFE_BASE_URL.to_string(),
            model,
            auth: AuthKind::Bearer,
            token,
            token_env,
            max_state_tokens: 24_000,
            max_branch_tokens: 4_000,
            max_concurrency: 12,
            requests_per_sec: 30.0,
            timeout_ms: 60_000,
            ..Self::default()
        }
    }

    pub fn openrouter_default(
        model: String,
        token: Option<String>,
        token_env: Option<String>,
        scoring_mode: ScoringMode,
    ) -> Self {
        let mut headers = BTreeMap::new();
        headers.insert("X-Title".to_string(), "grasp".to_string());
        Self {
            protocol: ProtocolKind::OpenAiChat,
            base_url: OPENROUTER_BASE_URL.to_string(),
            model,
            health_path: Some("/key".to_string()),
            auth: AuthKind::Bearer,
            token,
            token_env,
            headers,
            scoring_mode,
            require_parameters: scoring_mode == ScoringMode::Logprobs,
            max_state_tokens: 16_000,
            max_branch_tokens: 2_000,
            max_concurrency: 8,
            requests_per_sec: 20.0,
            timeout_ms: 90_000,
            ..Self::default()
        }
    }

    pub fn openai_default(
        base_url: String,
        model: String,
        auth: AuthKind,
        token: Option<String>,
        token_env: Option<String>,
        scoring_mode: ScoringMode,
    ) -> Self {
        Self {
            protocol: ProtocolKind::OpenAiChat,
            base_url: base_url.trim_end_matches('/').to_string(),
            model,
            auth,
            token,
            token_env,
            scoring_mode,
            max_state_tokens: 12_000,
            max_branch_tokens: 2_000,
            max_concurrency: 6,
            requests_per_sec: 20.0,
            timeout_ms: 120_000,
            ..Self::default()
        }
    }

    pub fn ollama_default(base_url: String, model: String, scoring_mode: ScoringMode) -> Self {
        Self {
            protocol: ProtocolKind::OpenAiChat,
            base_url: base_url.trim_end_matches('/').to_string(),
            model,
            auth: AuthKind::None,
            scoring_mode,
            max_state_tokens: 6_800,
            max_branch_tokens: 1_200,
            max_concurrency: 2,
            requests_per_sec: 20.0,
            timeout_ms: 180_000,
            ..Self::default()
        }
    }

    pub fn llama_cpp_default(base_url: String, model: String, scoring_mode: ScoringMode) -> Self {
        Self {
            protocol: ProtocolKind::OpenAiChat,
            base_url: base_url.trim_end_matches('/').to_string(),
            model,
            auth: AuthKind::None,
            scoring_mode,
            max_state_tokens: 6_800,
            max_branch_tokens: 1_200,
            max_concurrency: 4,
            requests_per_sec: 30.0,
            timeout_ms: 180_000,
            ..Self::default()
        }
    }

    pub fn vllm_default(
        base_url: String,
        model: String,
        token: Option<String>,
        scoring_mode: ScoringMode,
    ) -> Self {
        let auth = if token.as_deref().unwrap_or("").is_empty() {
            AuthKind::None
        } else {
            AuthKind::Bearer
        };
        Self {
            protocol: ProtocolKind::OpenAiChat,
            base_url: base_url.trim_end_matches('/').to_string(),
            model,
            auth,
            token,
            scoring_mode,
            max_state_tokens: 8_192,
            max_branch_tokens: 1_500,
            max_concurrency: 8,
            requests_per_sec: 40.0,
            timeout_ms: 120_000,
            ..Self::default()
        }
    }

    pub fn systemone_default(
        base_url: String,
        model: String,
        auth: AuthKind,
        token: Option<String>,
        username: Option<String>,
        password: Option<String>,
    ) -> Self {
        Self {
            protocol: ProtocolKind::SystemOne,
            base_url: base_url.trim_end_matches('/').to_string(),
            model,
            auth,
            token,
            username,
            password,
            max_state_tokens: 6_800,
            max_branch_tokens: 1_200,
            max_concurrency: 8,
            requests_per_sec: 20.0,
            timeout_ms: 120_000,
            ..Self::default()
        }
    }

    /// Validate structural config (URL, model, paths, numeric bounds) and that a credential
    /// source (`token`, `token_env`, or `token_cmd`) is configured when auth is required.
    pub fn validate_schema(&self) -> Result<(), ConfigError> {
        validate_base_url(&self.base_url)?;
        if self.model.trim().is_empty() || self.model.chars().any(char::is_whitespace) {
            return Err(ConfigError::Invalid(
                "model ID must be non-empty and contain no whitespace".into(),
            ));
        }
        if let Some(p) = &self.decision_path {
            validate_rel_path("decision_path", p)?;
            let rendered = p.replace("{model}", &self.model);
            validate_rel_path("decision_path (rendered)", &rendered)?;
        }
        if let Some(p) = &self.health_path {
            validate_rel_path("health_path", p)?;
        }
        if let Some(p) = &self.whoami_path {
            validate_rel_path("whoami_path", p)?;
        }
        if self.max_concurrency == 0 || self.max_concurrency > MAX_ALLOWED_CONCURRENCY {
            return Err(ConfigError::Invalid(format!(
                "max_concurrency must be between 1 and {MAX_ALLOWED_CONCURRENCY}"
            )));
        }
        if self.max_state_tokens < 512 {
            return Err(ConfigError::Invalid(
                "max_state_tokens must be >= 512".into(),
            ));
        }
        if self.timeout_ms < 1_000 {
            return Err(ConfigError::Invalid("timeout_ms must be >= 1000".into()));
        }
        match self.auth {
            AuthKind::Bearer | AuthKind::Header => {
                let has_source = self.token.as_deref().is_some_and(|s| !s.trim().is_empty())
                    || self.token_env.as_deref().is_some_and(|s| !s.trim().is_empty())
                    || self.token_cmd.as_ref().is_some_and(|c| !c.is_empty());
                if !has_source {
                    return Err(ConfigError::MissingCredentials);
                }
            }
            AuthKind::Basic => {
                if self.username.as_deref().unwrap_or("").is_empty()
                    || self.password.as_deref().unwrap_or("").is_empty()
                {
                    return Err(ConfigError::MissingCredentials);
                }
            }
            AuthKind::None => {}
        }
        Ok(())
    }

    pub fn validate(&self) -> Result<(), ConfigError> {
        self.validate_schema()?;
        if matches!(self.auth, AuthKind::Bearer | AuthKind::Header)
            && self.token.as_deref().unwrap_or("").trim().is_empty()
        {
            return Err(ConfigError::MissingCredentials);
        }
        Ok(())
    }

    /// Resolve `token_env` or `token_cmd` into `self.token` (in memory only) when `self.token`
    /// is empty. Never persists resolved secrets back to disk.
    pub fn materialize_credentials(
        &mut self,
        env_file_vars: &BTreeMap<String, String>,
    ) -> Result<(), ConfigError> {
        if !matches!(self.auth, AuthKind::Bearer | AuthKind::Header) {
            return Ok(());
        }
        if self.token.as_deref().is_some_and(|t| !t.trim().is_empty()) {
            return Ok(());
        }
        if let Some(env_name) = self.token_env.as_deref().map(str::trim).filter(|s| !s.is_empty())
            && let Some(val) = lookup_env(env_name, env_file_vars)
        {
            self.token = Some(val);
            return Ok(());
        }
        if let Some(cmd) = &self.token_cmd
            && let Some((program, args)) = cmd.split_first()
        {
            let output = Command::new(program)
                .args(args)
                .output()
                .map_err(|e| ConfigError::CredentialHelper(format!("{program}: {e}")))?;
            if !output.status.success() {
                let stderr = String::from_utf8_lossy(&output.stderr);
                return Err(ConfigError::CredentialHelper(format!(
                    "{program} exited with {}: {}",
                    output.status,
                    stderr.trim()
                )));
            }
            let secret = String::from_utf8_lossy(&output.stdout).trim().to_string();
            if secret.is_empty() {
                return Err(ConfigError::CredentialHelper(format!(
                    "{program} returned empty output"
                )));
            }
            self.token = Some(secret);
        }
        Ok(())
    }

    pub fn decision_url(&self) -> String {
        let base = self.base_url.trim_end_matches('/');
        if let Some(tpl) = self
            .decision_path
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let rendered = tpl.replace("{model}", &self.model);
            return format!("{base}/{}", rendered.trim_start_matches('/'));
        }
        match self.protocol {
            ProtocolKind::SystemOne => {
                if base.ends_with("/v1") {
                    format!("{base}/systemone")
                } else if base.ends_with("/systemone") {
                    base.to_string()
                } else {
                    format!("{base}/v1/systemone")
                }
            }
            ProtocolKind::OpenAiChat => {
                if base.ends_with("/chat/completions") {
                    base.to_string()
                } else if base.ends_with("/v1") {
                    format!("{base}/chat/completions")
                } else {
                    format!("{base}/v1/chat/completions")
                }
            }
        }
    }

    pub fn models_url(&self) -> String {
        let base = self.base_url.trim_end_matches('/');
        let root = base
            .strip_suffix("/chat/completions")
            .or_else(|| base.strip_suffix("/systemone"))
            .unwrap_or(base);
        if root.ends_with("/v1") {
            format!("{root}/models")
        } else {
            format!("{root}/v1/models")
        }
    }

    pub fn health_url(&self) -> String {
        let base = self.base_url.trim_end_matches('/');
        if let Some(path) = self
            .health_path
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return format!("{base}/{}", path.trim_start_matches('/'));
        }
        self.models_url()
    }

    pub fn whoami_url(&self) -> Option<String> {
        let base = self.base_url.trim_end_matches('/');
        self.whoami_path
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|p| format!("{base}/{}", p.trim_start_matches('/')))
    }

    pub fn display_host(&self) -> String {
        Url::parse(&self.base_url)
            .ok()
            .and_then(|u| u.host_str().map(ToString::to_string))
            .unwrap_or_else(|| self.base_url.clone())
    }

    /// Return a safe host display label that preserves well-known public/local endpoints
    /// while masking private/custom hostnames unless explicitly requested.
    pub fn display_host_masked(&self) -> String {
        let host = self.display_host();
        let lower = host.to_ascii_lowercase();
        if matches!(
            lower.as_str(),
            "api.typesafe.ai"
                | "openrouter.ai"
                | "api.openai.com"
                | "127.0.0.1"
                | "localhost"
                | "[::1]"
                | "::1"
        ) {
            return host;
        }
        let parts: Vec<&str> = host.split('.').collect();
        if parts.len() >= 3 {
            format!("*.{}", parts[parts.len() - 2..].join("."))
        } else {
            "[custom-host]".to_string()
        }
    }

    pub fn secret_values(&self) -> Vec<String> {
        let mut secrets = Vec::new();
        if let Some(t) = self.token.as_deref()
            && !t.is_empty()
        {
            secrets.push(t.to_string());
        }
        if let Some(p) = self.password.as_deref()
            && !p.is_empty()
        {
            secrets.push(p.to_string());
        }
        if let Some(u) = self.username.as_deref()
            && !u.is_empty()
        {
            secrets.push(u.to_string());
            if let Some(p) = self.password.as_deref()
                && !p.is_empty()
            {
                secrets.push(base64::engine::general_purpose::STANDARD.encode(format!("{u}:{p}")));
            }
        }
        for (name, val) in &self.headers {
            let trimmed = val.trim();
            if trimmed.is_empty() {
                continue;
            }
            let lower = name.to_ascii_lowercase();
            if lower.contains("auth")
                || lower.contains("key")
                || lower.contains("token")
                || lower.contains("secret")
                || lower.contains("cookie")
                || trimmed.len() >= 12
            {
                secrets.push(trimmed.to_string());
            }
        }
        secrets
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AppConfig {
    #[serde(default = "default_profile_name")]
    pub default_profile: String,
    #[serde(default)]
    pub profiles: IndexMap<String, ProfileConfig>,
}

fn default_profile_name() -> String {
    "default".to_string()
}

fn validate_rel_path(field: &str, path: &str) -> Result<(), ConfigError> {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return Ok(());
    }
    if trimmed.contains("://") || trimmed.contains('?') || trimmed.contains('#') || trimmed.contains("..") {
        return Err(ConfigError::Invalid(format!(
            "{field} must be a relative URL path without scheme, query, fragment, or `..`"
        )));
    }
    Ok(())
}

pub fn validate_base_url(raw: &str) -> Result<String, ConfigError> {
    let trimmed = raw.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        return Err(ConfigError::Invalid("base_url cannot be empty".into()));
    }
    let parsed = Url::parse(trimmed)
        .map_err(|_| ConfigError::Invalid("base_url must be a valid http(s) URL".into()))?;
    match parsed.scheme() {
        "https" => {}
        "http" => {
            let host = parsed.host_str().unwrap_or("");
            if host != "localhost" && host != "127.0.0.1" && host != "::1" && host != "[::1]" {
                return Err(ConfigError::Invalid(
                    "base_url must use https:// (http:// is allowed only for localhost/127.0.0.1/[::1])"
                        .into(),
                ));
            }
        }
        _ => {
            return Err(ConfigError::Invalid(
                "base_url must use https:// or http://".into(),
            ));
        }
    }
    if parsed.query().is_some()
        || parsed.fragment().is_some()
        || !parsed.username().is_empty()
        || parsed.password().is_some()
    {
        return Err(ConfigError::Invalid(
            "base_url must not contain credentials, query strings, or fragments".into(),
        ));
    }
    Ok(trimmed.to_string())
}

pub fn config_dir() -> PathBuf {
    if let Ok(dir) = std::env::var("GRASP_CONFIG_DIR")
        && !dir.trim().is_empty()
    {
        return PathBuf::from(dir);
    }
    if let Ok(xdg) = std::env::var("XDG_CONFIG_HOME")
        && !xdg.trim().is_empty()
    {
        return PathBuf::from(xdg).join("grasp");
    }
    if let Some(home) = std::env::var_os("HOME") {
        return PathBuf::from(home).join(".config").join("grasp");
    }
    ProjectDirs::from("", "", "grasp")
        .map(|d| d.config_dir().to_path_buf())
        .unwrap_or_else(|| PathBuf::from(".grasp"))
}

pub fn cache_dir() -> PathBuf {
    if let Ok(dir) = std::env::var("GRASP_CACHE_DIR")
        && !dir.trim().is_empty()
    {
        return PathBuf::from(dir);
    }
    if let Ok(xdg) = std::env::var("XDG_CACHE_HOME")
        && !xdg.trim().is_empty()
    {
        return PathBuf::from(xdg).join("grasp");
    }
    if let Some(home) = std::env::var_os("HOME") {
        return PathBuf::from(home).join(".cache").join("grasp");
    }
    ProjectDirs::from("", "", "grasp")
        .map(|d| d.cache_dir().to_path_buf())
        .unwrap_or_else(|| PathBuf::from(".grasp-cache"))
}

pub fn config_file_path() -> PathBuf {
    config_dir().join("config.toml")
}

pub fn providers_file_path() -> PathBuf {
    config_dir().join("providers.toml")
}

pub fn load_app_config() -> Result<AppConfig, ConfigError> {
    let path = config_file_path();
    if !path.exists() {
        return Ok(AppConfig::default());
    }
    let content = fs::read_to_string(&path)?;
    Ok(toml::from_str(&content)?)
}

pub fn save_app_config(config: &AppConfig) -> Result<PathBuf, ConfigError> {
    let dir = config_dir();
    fs::create_dir_all(&dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700))?;
    }
    let path = dir.join("config.toml");
    let content = toml::to_string_pretty(config)?;
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let tmp = dir.join(format!(".config.tmp.{}.{nanos}", std::process::id()));
    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let write_res = (|| -> std::io::Result<()> {
        let mut f = opts.open(&tmp)?;
        f.write_all(content.as_bytes())?;
        f.sync_all()?;
        Ok(())
    })();
    if let Err(e) = write_res {
        let _ = fs::remove_file(&tmp);
        return Err(ConfigError::Io(e));
    }
    #[cfg(windows)]
    if path.exists() {
        let _ = fs::remove_file(&path);
    }
    if let Err(e) = fs::rename(&tmp, &path) {
        let _ = fs::remove_file(&tmp);
        return Err(ConfigError::Io(e));
    }
    Ok(path)
}

/// Parse simple KEY=VALUE dotenv files (ignores comments and blank lines).
pub fn parse_env_file(path: &Path) -> Result<BTreeMap<String, String>, ConfigError> {
    let content = fs::read_to_string(path)?;
    let mut map = BTreeMap::new();
    for raw_line in content.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let line = line.strip_prefix("export ").unwrap_or(line).trim();
        if let Some((k, v)) = line.split_once('=') {
            let key = k.trim();
            if key.is_empty() {
                continue;
            }
            let mut val = v.trim();
            if val.len() >= 2
                && ((val.starts_with('"') && val.ends_with('"'))
                    || (val.starts_with('\'') && val.ends_with('\'')))
            {
                val = &val[1..val.len() - 1];
            }
            map.insert(key.to_string(), val.to_string());
        }
    }
    Ok(map)
}

fn lookup_env(name: &str, env_file_vars: &BTreeMap<String, String>) -> Option<String> {
    std::env::var(name)
        .ok()
        .filter(|v| !v.trim().is_empty())
        .or_else(|| env_file_vars.get(name).cloned().filter(|v| !v.trim().is_empty()))
}

#[derive(Debug, Clone, Default)]
pub struct ProfileOverrides {
    pub profile: Option<String>,
    pub concurrency: Option<usize>,
    pub timeout_ms: Option<u64>,
    pub max_state_tokens: Option<usize>,
    pub strategy: Option<RetrievalStrategy>,
    pub prompt_mode: Option<PromptMode>,
    pub scoring_mode: Option<ScoringMode>,
    pub env_file: Option<PathBuf>,
}

/// Resolve the active profile from `~/.config/grasp/config.toml`, process env vars (`GRASP_*`),
/// zero-config provider keys (`TYPESAFE_API_KEY`, `OPENROUTER_API_KEY`, `OPENAI_API_KEY`),
/// and an explicit dotenv file (`--env-file`). Never auto-loads dotenv files from CWD.
pub fn resolve_profile(overrides: &ProfileOverrides) -> Result<(String, ProfileConfig), ConfigError> {
    let file_cfg = load_app_config()?;
    let env_file_vars = if let Some(path) = &overrides.env_file {
        parse_env_file(path)?
    } else {
        BTreeMap::new()
    };

    let get_var = |name: &str| lookup_env(name, &env_file_vars);

    let requested_name = overrides
        .profile
        .clone()
        .or_else(|| get_var("GRASP_PROFILE"));

    let has_explicit_endpoint_env =
        get_var("GRASP_BASE_URL").is_some() || get_var("GRASP_PROTOCOL").is_some();
    let has_explicit_grasp_env = has_explicit_endpoint_env || get_var("GRASP_TOKEN").is_some();

    let (profile_name, mut profile) = if let Some(name) = requested_name {
        if name == "env" {
            ("env".to_string(), ProfileConfig::default())
        } else if let Some(p) = file_cfg.profiles.get(&name) {
            (name, p.clone())
        } else {
            return Err(ConfigError::UnknownProfile(name));
        }
    } else if has_explicit_endpoint_env {
        // Explicit GRASP_BASE_URL / GRASP_PROTOCOL without --profile starts cleanly from
        // defaults so saved-profile headers/tokens/paths cannot leak to a different host.
        ("env".to_string(), ProfileConfig::default())
    } else if let Some(p) = file_cfg.profiles.get(&file_cfg.default_profile) {
        (file_cfg.default_profile.clone(), p.clone())
    } else if let Some((name, p)) = file_cfg.profiles.first() {
        (name.clone(), p.clone())
    } else if !has_explicit_grasp_env {
        // Zero-config auto-detection for standard OSS provider environment variables.
        if let Some(key) = get_var("TYPESAFE_API_KEY") {
            let model = get_var("TYPESAFE_DEFAULT_MODEL")
                .unwrap_or_else(|| TYPESAFE_DEFAULT_MODEL.to_string());
            (
                "typesafe-env".to_string(),
                ProfileConfig::typesafe_default(model, Some(key), None),
            )
        } else if let Some(key) = get_var("OPENROUTER_API_KEY") {
            let model = get_var("OPENROUTER_MODEL")
                .unwrap_or_else(|| OPENROUTER_DEFAULT_MODEL.to_string());
            (
                "openrouter-env".to_string(),
                ProfileConfig::openrouter_default(model, Some(key), None, ScoringMode::Json),
            )
        } else if let Some(key) = get_var("OPENAI_API_KEY") {
            let model =
                get_var("OPENAI_MODEL").unwrap_or_else(|| OPENAI_DEFAULT_MODEL.to_string());
            (
                "openai-env".to_string(),
                ProfileConfig::openai_default(
                    OPENAI_BASE_URL.to_string(),
                    model,
                    AuthKind::Bearer,
                    Some(key),
                    None,
                    ScoringMode::Json,
                ),
            )
        } else {
            ("env".to_string(), ProfileConfig::default())
        }
    } else {
        ("env".to_string(), ProfileConfig::default())
    };

    if let Some(proto_raw) = get_var("GRASP_PROTOCOL") {
        profile.protocol = ProtocolKind::parse(&proto_raw)?;
    }
    if let Some(mode_raw) = get_var("GRASP_SCORING_MODE") {
        profile.scoring_mode = ScoringMode::parse(&mode_raw)?;
    }
    if let Some(url) = get_var("GRASP_BASE_URL") {
        profile.base_url = url.trim_end_matches('/').to_string();
    }
    if let Some(path) = get_var("GRASP_DECISION_PATH") {
        profile.decision_path = Some(path);
    }
    if let Some(path) = get_var("GRASP_HEALTH_PATH") {
        profile.health_path = Some(path);
    }
    if let Some(path) = get_var("GRASP_WHOAMI_PATH") {
        profile.whoami_path = Some(path);
    }
    if let Some(model) = get_var("GRASP_MODEL") {
        profile.model = model;
    }
    if let Some(header_name) = get_var("GRASP_HEADER_NAME") {
        profile.header_name = Some(header_name);
    }
    if let Some(token_env) = get_var("GRASP_TOKEN_ENV") {
        profile.token_env = Some(token_env);
        profile.token = None;
    }
    if let Some(token) = get_var("GRASP_TOKEN") {
        if profile.auth == AuthKind::None || profile.auth == AuthKind::Basic {
            profile.auth = AuthKind::Bearer;
        }
        profile.token = Some(token);
    }
    if let (Some(u), Some(p)) = (get_var("GRASP_USER"), get_var("GRASP_PASS")) {
        profile.auth = AuthKind::Basic;
        profile.username = Some(u);
        profile.password = Some(p);
    }
    if let Some(auth_raw) = get_var("GRASP_AUTH") {
        profile.auth = AuthKind::parse(&auth_raw)?;
    }
    if let Some(req_params) = get_var("GRASP_REQUIRE_PARAMETERS") {
        profile.require_parameters = matches!(
            req_params.trim().to_ascii_lowercase().as_str(),
            "1" | "true" | "yes"
        );
    }
    if let Some(c) = overrides
        .concurrency
        .or_else(|| get_var("GRASP_CONCURRENCY").and_then(|v| v.parse::<usize>().ok()))
    {
        profile.max_concurrency = c;
    }
    if let Some(t) = overrides
        .timeout_ms
        .or_else(|| get_var("GRASP_TIMEOUT_MS").and_then(|v| v.parse::<u64>().ok()))
    {
        profile.timeout_ms = t;
    }
    if let Some(m) = overrides
        .max_state_tokens
        .or_else(|| get_var("GRASP_MAX_STATE_TOKENS").and_then(|v| v.parse::<usize>().ok()))
    {
        profile.max_state_tokens = m;
    }
    if let Some(s) = overrides.strategy {
        profile.strategy = s;
    }
    if let Some(pm) = overrides.prompt_mode {
        profile.prompt_mode = pm;
    }
    if let Some(sm) = overrides.scoring_mode {
        profile.scoring_mode = sm;
    }

    profile.materialize_credentials(&env_file_vars)?;
    profile.validate()?;
    Ok((profile_name, profile))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_urls_strictly() {
        assert!(validate_base_url("https://example.com").is_ok());
        assert!(validate_base_url("http://127.0.0.1:8008").is_ok());
        assert!(validate_base_url("http://[::1]:8008").is_ok());
        assert!(validate_base_url("http://localhost:11434/v1/").is_ok());
        assert!(validate_base_url("http://example.com").is_err());
        assert!(validate_base_url("https://user:pass@example.com").is_err());
        assert!(validate_base_url("https://example.com?foo=bar").is_err());
    }

    #[test]
    fn validates_concurrency_model_path_and_redacts_header_secrets() {
        let mut p = ProfileConfig::systemone_default(
            "https://gateway.example.com".into(),
            "../admin?x=1".into(),
            AuthKind::Bearer,
            Some("tok-123".into()),
            None,
            None,
        );
        p.decision_path = Some("/infer/{model}".into());
        assert!(p.validate_schema().is_err());

        p.model = "12b".into();
        p.max_concurrency = MAX_ALLOWED_CONCURRENCY + 1;
        assert!(p.validate_schema().is_err());
        p.max_concurrency = 4;
        assert!(p.validate_schema().is_ok());

        p.headers.insert("X-Api-Key".into(), "hdr-secret-999".into());
        p.username = Some("alice".into());
        p.password = Some("s3cr3t!".into());
        let secrets = p.secret_values();
        assert!(secrets.contains(&"tok-123".to_string()));
        assert!(secrets.contains(&"hdr-secret-999".to_string()));
        assert!(secrets.contains(&"alice".to_string()));
        assert!(
            secrets.contains(&base64::engine::general_purpose::STANDARD.encode("alice:s3cr3t!"))
        );
    }

    #[test]
    fn unreadable_env_file_returns_io_error() {
        let missing = PathBuf::from("/nonexistent/grasp-missing.env");
        assert!(parse_env_file(&missing).is_err());
    }

    #[test]
    fn computes_protocol_and_custom_route_urls() {
        let ts = ProfileConfig::typesafe_default("jev-latest".into(), Some("k".into()), None);
        assert_eq!(ts.decision_url(), "https://api.typesafe.ai/v1/systemone");
        assert_eq!(ts.health_url(), "https://api.typesafe.ai/v1/models");
        assert_eq!(ts.models_url(), "https://api.typesafe.ai/v1/models");
        assert_eq!(ts.whoami_url(), None);

        let or = ProfileConfig::openrouter_default(
            "openai/gpt-4.1-mini".into(),
            Some("k".into()),
            None,
            ScoringMode::Json,
        );
        assert_eq!(or.decision_url(), "https://openrouter.ai/api/v1/chat/completions");
        assert_eq!(or.health_url(), "https://openrouter.ai/api/v1/key");
        assert_eq!(or.models_url(), "https://openrouter.ai/api/v1/models");

        let ollama = ProfileConfig::ollama_default(
            OLLAMA_DEFAULT_BASE_URL.into(),
            "qwen2.5-coder:7b".into(),
            ScoringMode::Json,
        );
        assert_eq!(ollama.decision_url(), "http://127.0.0.1:11434/v1/chat/completions");
        assert_eq!(ollama.models_url(), "http://127.0.0.1:11434/v1/models");

        let mut custom = ProfileConfig::systemone_default(
            "https://gateway.example.com/".into(),
            "12b".into(),
            AuthKind::Bearer,
            Some("tok".into()),
            None,
            None,
        );
        custom.decision_path = Some("/infer/{model}".into());
        custom.health_path = Some("/inference".into());
        custom.whoami_path = Some("/infer/whoami".into());
        assert_eq!(custom.decision_url(), "https://gateway.example.com/infer/12b");
        assert_eq!(custom.health_url(), "https://gateway.example.com/inference");
        assert_eq!(
            custom.whoami_url().as_deref(),
            Some("https://gateway.example.com/infer/whoami")
        );
    }

    #[test]
    fn materializes_token_from_env_map() {
        let mut p = ProfileConfig::typesafe_default(
            "jev-latest".into(),
            None,
            Some("TEST_KEY_FOR_GRASP".into()),
        );
        let mut env_map = BTreeMap::new();
        env_map.insert("TEST_KEY_FOR_GRASP".into(), "secret-123".into());
        p.materialize_credentials(&env_map).unwrap();
        assert_eq!(p.token.as_deref(), Some("secret-123"));
        assert!(p.validate().is_ok());
    }

    #[test]
    fn roundtrips_protocol_serde_names_cleanly() {
        let p = ProfileConfig::openrouter_default(
            "openai/gpt-4.1-mini".into(),
            None,
            Some("OPENROUTER_API_KEY".into()),
            ScoringMode::Logprobs,
        );
        let encoded = toml::to_string(&p).unwrap();
        assert!(encoded.contains("protocol = \"openai-chat\""), "{encoded}");
        assert!(encoded.contains("scoring_mode = \"logprobs\""), "{encoded}");
        let decoded: ProfileConfig = toml::from_str(&encoded).unwrap();
        assert_eq!(decoded.protocol, ProtocolKind::OpenAiChat);
        assert_eq!(decoded.scoring_mode, ScoringMode::Logprobs);
    }

    #[test]
    fn materializes_token_from_credential_helper_command() {
        let mut p = ProfileConfig::typesafe_default("jev-latest".into(), None, None);
        p.token_cmd = Some(vec!["/bin/echo".into(), "helper-secret-tok".into()]);
        p.materialize_credentials(&BTreeMap::new()).unwrap();
        assert_eq!(p.token.as_deref(), Some("helper-secret-tok"));
    }
}
