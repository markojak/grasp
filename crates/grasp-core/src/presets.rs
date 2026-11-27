use crate::config::{
    providers_file_path, AuthKind, ConfigError, ProfileConfig, ProtocolKind, ScoringMode,
    LLAMA_CPP_DEFAULT_BASE_URL, LOCAL_SYSTEMONE_DEFAULT_BASE_URL, OLLAMA_DEFAULT_BASE_URL,
    OPENAI_BASE_URL, OPENAI_DEFAULT_MODEL, OPENROUTER_BASE_URL, OPENROUTER_DEFAULT_MODEL,
    TYPESAFE_BASE_URL, TYPESAFE_DEFAULT_MODEL, VLLM_DEFAULT_BASE_URL,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

/// Reusable provider template shown in `grasp auth` and selectable via `--preset`.
/// Custom organization or self-hosted templates can be added in `~/.config/grasp/providers.toml`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProviderPreset {
    pub id: String,
    pub label: String,
    pub hint: String,
    #[serde(default)]
    pub protocol: ProtocolKind,
    #[serde(default)]
    pub scoring_mode: ScoringMode,
    pub base_url: String,
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub auth: AuthKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub header_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_env: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub health_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub whoami_path: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub headers: BTreeMap<String, String>,
    #[serde(default)]
    pub require_parameters: bool,
    #[serde(default = "default_max_state_tokens")]
    pub max_state_tokens: usize,
    #[serde(default = "default_max_branch_tokens")]
    pub max_branch_tokens: usize,
    #[serde(default = "default_max_concurrency")]
    pub max_concurrency: usize,
    #[serde(default = "default_rps")]
    pub requests_per_sec: f64,
    #[serde(default = "default_timeout_ms")]
    pub timeout_ms: u64,
    #[serde(default)]
    pub default_profile_name: Option<String>,
    /// Whether this preset supports querying `GET .../models` to pick a model interactively.
    #[serde(default)]
    pub discover_models: bool,
}

fn default_max_state_tokens() -> usize {
    6_800
}
fn default_max_branch_tokens() -> usize {
    1_200
}
fn default_max_concurrency() -> usize {
    6
}
fn default_rps() -> f64 {
    20.0
}
fn default_timeout_ms() -> u64 {
    60_000
}

impl ProviderPreset {
    pub fn to_profile(&self) -> ProfileConfig {
        ProfileConfig {
            protocol: self.protocol,
            base_url: self.base_url.trim_end_matches('/').to_string(),
            model: self.model.clone(),
            decision_path: self.decision_path.clone(),
            health_path: self.health_path.clone(),
            whoami_path: self.whoami_path.clone(),
            auth: self.auth,
            header_name: self.header_name.clone(),
            token: None,
            token_env: self.token_env.clone(),
            token_cmd: None,
            username: None,
            password: None,
            headers: self.headers.clone(),
            scoring_mode: self.scoring_mode,
            require_parameters: self.require_parameters,
            max_state_tokens: self.max_state_tokens,
            max_branch_tokens: self.max_branch_tokens,
            max_concurrency: self.max_concurrency,
            requests_per_sec: self.requests_per_sec,
            timeout_ms: self.timeout_ms,
            ..ProfileConfig::default()
        }
    }

    pub fn suggested_profile_name(&self, model: &str) -> String {
        if let Some(name) = &self.default_profile_name
            && !name.trim().is_empty()
        {
            return name.replace("{model}", model);
        }
        self.id.clone()
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ProvidersFile {
    #[serde(default)]
    pub providers: Vec<ProviderPreset>,
}

pub fn built_in_presets() -> Vec<ProviderPreset> {
    let mut openrouter_headers = BTreeMap::new();
    openrouter_headers.insert("X-Title".to_string(), "grasp".to_string());

    vec![
        ProviderPreset {
            id: "typesafe".into(),
            label: "TypeSafe AI (System One)".into(),
            hint: "Native /v1/systemone decision API (jev-latest, TYPESAFE_API_KEY)".into(),
            protocol: ProtocolKind::SystemOne,
            scoring_mode: ScoringMode::Json,
            base_url: TYPESAFE_BASE_URL.into(),
            model: TYPESAFE_DEFAULT_MODEL.into(),
            auth: AuthKind::Bearer,
            header_name: None,
            token_env: Some("TYPESAFE_API_KEY".into()),
            decision_path: None,
            health_path: None,
            whoami_path: None,
            headers: BTreeMap::new(),
            require_parameters: false,
            max_state_tokens: 24_000,
            max_branch_tokens: 4_000,
            max_concurrency: 12,
            requests_per_sec: 30.0,
            timeout_ms: 60_000,
            default_profile_name: Some("typesafe".into()),
            discover_models: true,
        },
        ProviderPreset {
            id: "openrouter".into(),
            label: "OpenRouter".into(),
            hint: "Any model via openrouter.ai (batched JSON or logprobs, OPENROUTER_API_KEY)".into(),
            protocol: ProtocolKind::OpenAiChat,
            scoring_mode: ScoringMode::Json,
            base_url: OPENROUTER_BASE_URL.into(),
            model: OPENROUTER_DEFAULT_MODEL.into(),
            auth: AuthKind::Bearer,
            header_name: None,
            token_env: Some("OPENROUTER_API_KEY".into()),
            decision_path: None,
            health_path: Some("/key".into()),
            whoami_path: None,
            headers: openrouter_headers,
            require_parameters: false,
            max_state_tokens: 16_000,
            max_branch_tokens: 2_000,
            max_concurrency: 8,
            requests_per_sec: 20.0,
            timeout_ms: 90_000,
            default_profile_name: Some("openrouter".into()),
            discover_models: false,
        },
        ProviderPreset {
            id: "ollama".into(),
            label: "Local — Ollama".into(),
            hint: "Local OpenAI-compatible server at http://127.0.0.1:11434/v1".into(),
            protocol: ProtocolKind::OpenAiChat,
            scoring_mode: ScoringMode::Json,
            base_url: OLLAMA_DEFAULT_BASE_URL.into(),
            model: "qwen2.5-coder:7b".into(),
            auth: AuthKind::None,
            header_name: None,
            token_env: None,
            decision_path: None,
            health_path: None,
            whoami_path: None,
            headers: BTreeMap::new(),
            require_parameters: false,
            max_state_tokens: 6_800,
            max_branch_tokens: 1_200,
            max_concurrency: 2,
            requests_per_sec: 20.0,
            timeout_ms: 180_000,
            default_profile_name: Some("ollama".into()),
            discover_models: true,
        },
        ProviderPreset {
            id: "llama-cpp".into(),
            label: "Local — llama.cpp (llama-server)".into(),
            hint: "Local llama-server at http://127.0.0.1:8080/v1 (logprobs + KV prefix cache)".into(),
            protocol: ProtocolKind::OpenAiChat,
            scoring_mode: ScoringMode::Logprobs,
            base_url: LLAMA_CPP_DEFAULT_BASE_URL.into(),
            model: "local".into(),
            auth: AuthKind::None,
            header_name: None,
            token_env: None,
            decision_path: None,
            health_path: None,
            whoami_path: None,
            headers: BTreeMap::new(),
            require_parameters: false,
            max_state_tokens: 6_800,
            max_branch_tokens: 1_200,
            max_concurrency: 4,
            requests_per_sec: 30.0,
            timeout_ms: 180_000,
            default_profile_name: Some("llama-cpp".into()),
            discover_models: true,
        },
        ProviderPreset {
            id: "vllm".into(),
            label: "Local / Self-Hosted — vLLM / SGLang".into(),
            hint: "OpenAI-compatible server at http://127.0.0.1:8000/v1 (logprobs + prefix cache)".into(),
            protocol: ProtocolKind::OpenAiChat,
            scoring_mode: ScoringMode::Logprobs,
            base_url: VLLM_DEFAULT_BASE_URL.into(),
            model: "default".into(),
            auth: AuthKind::None,
            header_name: None,
            token_env: None,
            decision_path: None,
            health_path: None,
            whoami_path: None,
            headers: BTreeMap::new(),
            require_parameters: false,
            max_state_tokens: 8_192,
            max_branch_tokens: 1_500,
            max_concurrency: 8,
            requests_per_sec: 40.0,
            timeout_ms: 120_000,
            default_profile_name: Some("vllm".into()),
            discover_models: true,
        },
        ProviderPreset {
            id: "local-systemone".into(),
            label: "Local — System One Server".into(),
            hint: "Local /v1/systemone server at http://127.0.0.1:8008 (no auth)".into(),
            protocol: ProtocolKind::SystemOne,
            scoring_mode: ScoringMode::Json,
            base_url: LOCAL_SYSTEMONE_DEFAULT_BASE_URL.into(),
            model: "default".into(),
            auth: AuthKind::None,
            header_name: None,
            token_env: None,
            decision_path: None,
            health_path: None,
            whoami_path: None,
            headers: BTreeMap::new(),
            require_parameters: false,
            max_state_tokens: 6_800,
            max_branch_tokens: 1_200,
            max_concurrency: 4,
            requests_per_sec: 30.0,
            timeout_ms: 120_000,
            default_profile_name: Some("local-systemone".into()),
            discover_models: true,
        },
        ProviderPreset {
            id: "openai".into(),
            label: "OpenAI".into(),
            hint: "Direct OpenAI Chat Completions API (OPENAI_API_KEY)".into(),
            protocol: ProtocolKind::OpenAiChat,
            scoring_mode: ScoringMode::Json,
            base_url: OPENAI_BASE_URL.into(),
            model: OPENAI_DEFAULT_MODEL.into(),
            auth: AuthKind::Bearer,
            header_name: None,
            token_env: Some("OPENAI_API_KEY".into()),
            decision_path: None,
            health_path: None,
            whoami_path: None,
            headers: BTreeMap::new(),
            require_parameters: false,
            max_state_tokens: 16_000,
            max_branch_tokens: 2_000,
            max_concurrency: 8,
            requests_per_sec: 20.0,
            timeout_ms: 90_000,
            default_profile_name: Some("openai".into()),
            discover_models: false,
        },
        ProviderPreset {
            id: "systemone-custom".into(),
            label: "Custom System One Gateway".into(),
            hint: "Self-hosted /v1/systemone or custom path template (Bearer / Basic / Header / None)".into(),
            protocol: ProtocolKind::SystemOne,
            scoring_mode: ScoringMode::Json,
            base_url: String::new(),
            model: String::new(),
            auth: AuthKind::Bearer,
            header_name: None,
            token_env: None,
            decision_path: None,
            health_path: None,
            whoami_path: None,
            headers: BTreeMap::new(),
            require_parameters: false,
            max_state_tokens: 6_800,
            max_branch_tokens: 1_200,
            max_concurrency: 4,
            requests_per_sec: 20.0,
            timeout_ms: 60_000,
            default_profile_name: Some("systemone".into()),
            discover_models: false,
        },
        ProviderPreset {
            id: "openai-custom".into(),
            label: "Custom OpenAI-Compatible Endpoint".into(),
            hint: "LM Studio, MLX-LM, Together, Groq, LiteLLM, or private proxy".into(),
            protocol: ProtocolKind::OpenAiChat,
            scoring_mode: ScoringMode::Json,
            base_url: String::new(),
            model: String::new(),
            auth: AuthKind::Bearer,
            header_name: None,
            token_env: None,
            decision_path: None,
            health_path: None,
            whoami_path: None,
            headers: BTreeMap::new(),
            require_parameters: false,
            max_state_tokens: 12_000,
            max_branch_tokens: 2_000,
            max_concurrency: 6,
            requests_per_sec: 20.0,
            timeout_ms: 120_000,
            default_profile_name: Some("custom-openai".into()),
            discover_models: true,
        },
    ]
}

pub fn load_custom_presets_from(path: &Path) -> Result<Vec<ProviderPreset>, ConfigError> {
    if !path.exists() {
        return Ok(Vec::new());
    }
    let content = fs::read_to_string(path)?;
    let parsed: ProvidersFile = toml::from_str(&content)?;
    Ok(parsed.providers)
}

/// Load custom presets from `~/.config/grasp/providers.toml` (placed first so org/custom
/// entries appear at the top of `grasp auth`) followed by built-in public presets.
pub fn load_all_presets() -> Result<Vec<ProviderPreset>, ConfigError> {
    let mut presets = load_custom_presets_from(&providers_file_path())?;
    let custom_ids: std::collections::HashSet<String> =
        presets.iter().map(|p| p.id.clone()).collect();
    for builtin in built_in_presets() {
        if !custom_ids.contains(&builtin.id) {
            presets.push(builtin);
        }
    }
    Ok(presets)
}

pub fn find_preset(id: &str) -> Result<Option<ProviderPreset>, ConfigError> {
    let needle = id.trim().to_ascii_lowercase();
    let presets = load_all_presets()?;
    Ok(presets
        .into_iter()
        .find(|p| p.id.to_ascii_lowercase() == needle))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn loads_custom_providers_toml_with_route_templates() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("providers.toml");
        fs::write(
            &path,
            r#"
[[providers]]
id = "corp-gateway"
label = "Corp Gateway"
hint = "Private API Gateway System One endpoint"
protocol = "systemone"
base_url = "https://gateway.internal.example.com"
decision_path = "/infer/{model}"
health_path = "/inference"
whoami_path = "/infer/whoami"
model = "12b"
auth = "bearer"
max_state_tokens = 6200
max_concurrency = 4
timeout_ms = 28000
default_profile_name = "corp-{model}"
"#,
        )
        .unwrap();

        let loaded = load_custom_presets_from(&path).unwrap();
        assert_eq!(loaded.len(), 1);
        let p = loaded[0].to_profile();
        assert_eq!(
            p.decision_url(),
            "https://gateway.internal.example.com/infer/12b"
        );
        assert_eq!(
            p.health_url(),
            "https://gateway.internal.example.com/inference"
        );
        assert_eq!(
            p.whoami_url().as_deref(),
            Some("https://gateway.internal.example.com/infer/whoami")
        );
        assert_eq!(loaded[0].suggested_profile_name("12b"), "corp-12b");
    }
}
