use anyhow::{anyhow, Context, Result};
use grasp_core::client::{build_http_backend, discover_models, EvalMeta, Evaluator};
use grasp_core::config::{
    load_app_config, save_app_config, validate_base_url, AuthKind, ProfileConfig, ProtocolKind,
    ScoringMode,
};
use grasp_core::presets::{find_preset, load_all_presets, ProviderPreset};
use grasp_core::protocol::{QuestionSpec, SystemOneRequest};
use indexmap::IndexMap;
use serde_json::json;
use std::collections::BTreeMap;
use std::io::Read;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

#[derive(Debug, Clone)]
pub struct AuthCliArgs {
    pub profile: Option<String>,
    pub preset: Option<String>,
    pub protocol: Option<String>,
    pub scoring_mode: Option<String>,
    pub base_url: Option<String>,
    pub decision_path: Option<String>,
    pub health_path: Option<String>,
    pub whoami_path: Option<String>,
    pub model: Option<String>,
    pub auth_kind: Option<String>,
    pub header_name: Option<String>,
    pub token_env: Option<String>,
    pub username: Option<String>,
    pub headers: Vec<String>,
    pub require_parameters: bool,
    pub max_state_tokens: Option<usize>,
    pub concurrency: Option<usize>,
    pub timeout_ms: Option<u64>,
    pub stdin: bool,
    pub set_default: bool,
    pub no_verify: bool,
}

fn validate_profile_name(raw: &str) -> Result<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.chars().any(char::is_whitespace)
        || trimmed.eq_ignore_ascii_case("env")
        || trimmed.contains('[')
        || trimmed.contains(']')
    {
        anyhow::bail!(
            "invalid profile name `{trimmed}`; use a non-empty name without whitespace or brackets (and not `env`)"
        );
    }
    Ok(trimmed.to_string())
}

pub async fn run_auth(args: AuthCliArgs, cancelled: Arc<AtomicBool>) -> Result<()> {
    // Load existing config upfront so a corrupt config.toml fails loudly instead of being wiped.
    let mut cfg = load_app_config()
        .context("failed to read existing ~/.config/grasp/config.toml (fix or remove it before running `grasp auth`)")?;

    let (profile_name, profile_to_save) = if args.stdin {
        build_non_interactive(args.clone())?
    } else {
        build_interactive(&args).await?
    };

    let profile_name = validate_profile_name(&profile_name)?;

    profile_to_save
        .validate_schema()
        .map_err(|e| anyhow!("invalid configuration: {e}"))?;

    if !args.no_verify {
        let mut verify_copy = profile_to_save.clone();
        let verify_res = verify_copy
            .materialize_credentials(&BTreeMap::new())
            .and_then(|_| verify_copy.validate());

        if args.stdin {
            verify_res.map_err(|e| anyhow!("cannot verify credentials: {e}"))?;
            eprintln!(
                "Verifying {} ({})...",
                profile_name,
                verify_copy.display_host_masked()
            );
            let detail = verify_profile(&profile_name, &verify_copy, cancelled, false).await?;
            eprintln!("Verified: {detail}");
        } else {
            let spinner = cliclack::spinner();
            spinner.start(format!(
                "Verifying connection to {} ({})...",
                verify_copy.display_host_masked(),
                verify_copy.model
            ));
            let res = match verify_res {
                Ok(()) => verify_profile(&profile_name, &verify_copy, cancelled.clone(), false).await,
                Err(e) => Err(anyhow!("{e}")),
            };
            match res {
                Ok(detail) => spinner.stop(format!("Verified: {detail}")),
                Err(err) => {
                    spinner.error(format!("Verification failed: {err}"));
                    let keep = cliclack::confirm("Save this profile anyway?")
                        .initial_value(false)
                        .interact()?;
                    if !keep {
                        cliclack::outro_cancel("Aborted; config unchanged.")?;
                        return Err(err);
                    }
                }
            }
        }
    }

    let has_other_default =
        !cfg.profiles.is_empty() && !cfg.default_profile.is_empty() && cfg.default_profile != profile_name;
    let make_default = if !has_other_default || args.set_default {
        true
    } else if args.stdin {
        false
    } else {
        cliclack::confirm(format!(
            "Make `{profile_name}` the default profile (currently `{}`)?",
            cfg.default_profile
        ))
        .initial_value(true)
        .interact()?
    };

    if make_default || cfg.profiles.is_empty() {
        cfg.default_profile = profile_name.clone();
    }
    cfg.profiles
        .insert(profile_name.clone(), profile_to_save.clone());
    let saved_path = save_app_config(&cfg).context("failed to write config file")?;

    let default_note = if cfg.default_profile == profile_name {
        " [default]"
    } else {
        ""
    };
    if args.stdin {
        println!(
            "Saved profile `{}`{} ({}) to {}",
            profile_name,
            default_note,
            profile_to_save.display_host_masked(),
            saved_path.display()
        );
    } else {
        cliclack::outro(format!(
            "Saved profile `{}`{} ({}) -> {}",
            profile_name,
            default_note,
            profile_to_save.display_host_masked(),
            saved_path.display()
        ))?;
    }
    Ok(())
}

fn parse_headers(raw: &[String]) -> Result<BTreeMap<String, String>> {
    let mut map = BTreeMap::new();
    for entry in raw {
        let (k, v) = entry
            .split_once('=')
            .or_else(|| entry.split_once(':'))
            .ok_or_else(|| anyhow!("invalid --header `{entry}`; expected `Name=Value`"))?;
        let key = k.trim();
        let val = v.trim();
        if key.is_empty() {
            anyhow::bail!("empty header name in `{entry}`");
        }
        map.insert(key.to_string(), val.to_string());
    }
    Ok(map)
}

fn build_non_interactive(args: AuthCliArgs) -> Result<(String, ProfileConfig)> {
    let preset: Option<ProviderPreset> = match &args.preset {
        Some(id) => Some(
            find_preset(id)?
                .ok_or_else(|| anyhow!("unknown --preset `{id}`; run `grasp auth` to list providers"))?,
        ),
        None => None,
    };

    let mut profile = match &preset {
        Some(p) => p.to_profile(),
        None => ProfileConfig::default(),
    };

    if let Some(proto) = &args.protocol {
        profile.protocol = ProtocolKind::parse(proto)?;
    }
    if let Some(mode) = &args.scoring_mode {
        profile.scoring_mode = ScoringMode::parse(mode)?;
    }
    if let Some(url) = &args.base_url {
        profile.base_url = validate_base_url(url)?;
    } else if !profile.base_url.is_empty() {
        profile.base_url = validate_base_url(&profile.base_url)?;
    } else {
        anyhow::bail!("--base-url is required");
    }
    if let Some(p) = &args.decision_path {
        profile.decision_path = Some(p.clone());
    }
    if let Some(p) = &args.health_path {
        profile.health_path = Some(p.clone());
    }
    if let Some(p) = &args.whoami_path {
        profile.whoami_path = Some(p.clone());
    }
    if let Some(m) = &args.model {
        profile.model = m.trim().to_string();
    }
    if profile.model.trim().is_empty() {
        anyhow::bail!("--model is required");
    }
    if let Some(auth_raw) = &args.auth_kind {
        profile.auth = AuthKind::parse(auth_raw)?;
    }
    if let Some(hn) = &args.header_name {
        profile.header_name = Some(hn.trim().to_string());
    }
    if let Some(tenv) = &args.token_env {
        profile.token_env = Some(tenv.trim().to_string());
        profile.token = None;
    }
    for (k, v) in parse_headers(&args.headers)? {
        profile.headers.insert(k, v);
    }
    if args.require_parameters {
        profile.require_parameters = true;
    }
    if let Some(ms) = args.max_state_tokens {
        profile.max_state_tokens = ms;
    }
    if let Some(c) = args.concurrency {
        profile.max_concurrency = c;
    }
    if let Some(t) = args.timeout_ms {
        profile.timeout_ms = t;
    }

    // Validate --username and --profile BEFORE blocking on stdin.
    let basic_user = if profile.auth == AuthKind::Basic {
        let user = args
            .username
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| anyhow!("--username is required when --auth basic"))?;
        Some(user.to_string())
    } else {
        None
    };

    let profile_name = validate_profile_name(&args.profile.unwrap_or_else(|| match &preset {
        Some(p) => p.suggested_profile_name(&profile.model),
        None => match profile.protocol {
            ProtocolKind::SystemOne => "systemone".to_string(),
            ProtocolKind::OpenAiChat => "openai-chat".to_string(),
        },
    }))?;

    let needs_inline_secret = match profile.auth {
        AuthKind::None => false,
        AuthKind::Bearer | AuthKind::Header => args.token_env.is_none(),
        AuthKind::Basic => true,
    };

    if needs_inline_secret {
        let mut secret = String::new();
        std::io::stdin()
            .read_to_string(&mut secret)
            .context("failed to read credential from stdin")?;
        let secret = secret.trim().to_string();
        match profile.auth {
            AuthKind::Bearer | AuthKind::Header => {
                if !secret.is_empty() {
                    profile.token = Some(secret);
                    profile.token_env = None;
                } else if profile.token_env.is_none() {
                    anyhow::bail!(
                        "pipe the API key / bearer token on stdin (or pass --token-env ENV_VAR)"
                    );
                }
            }
            AuthKind::Basic => {
                if secret.is_empty() {
                    anyhow::bail!("pipe the basic-auth password on stdin");
                }
                profile.username = basic_user;
                profile.password = Some(secret);
            }
            AuthKind::None => {}
        }
    }

    Ok((profile_name, profile))
}

async fn build_interactive(args: &AuthCliArgs) -> Result<(String, ProfileConfig)> {
    cliclack::intro("grasp auth — configure a decision model backend")?;

    let presets = load_all_presets()?;
    let selected_id: String = if let Some(preset_id) = &args.preset {
        preset_id.clone()
    } else {
        let mut sel = cliclack::select("Select model provider");
        for p in &presets {
            sel = sel.item(p.id.clone(), p.label.clone(), p.hint.clone());
        }
        sel.interact()?
    };

    let preset = presets
        .into_iter()
        .find(|p| p.id.eq_ignore_ascii_case(&selected_id))
        .ok_or_else(|| anyhow!("unknown provider preset `{selected_id}`"))?;

    let mut profile = preset.to_profile();
    if let Some(proto) = &args.protocol {
        profile.protocol = ProtocolKind::parse(proto)?;
    }
    let is_custom = preset.id == "systemone-custom" || preset.id == "openai-custom";

    // 1. Base URL
    let default_url = args
        .base_url
        .as_deref()
        .unwrap_or(profile.base_url.as_str())
        .to_string();
    let url_prompt = if is_custom {
        "Endpoint base URL (e.g. https://api.example.com/v1 or http://127.0.0.1:1234/v1)"
    } else {
        "Endpoint base URL"
    };
    let mut url_input = cliclack::input(url_prompt);
    if !default_url.is_empty() {
        url_input = url_input.default_input(&default_url);
    }
    let base_url: String = url_input
        .validate(|v: &String| validate_base_url(v).map(|_| ()).map_err(|e| e.to_string()))
        .interact()?;
    profile.base_url = validate_base_url(&base_url)?;

    // 2. Custom System One route overrides (optional)
    if preset.id == "systemone-custom" {
        let dpath: String = cliclack::input(
            "Decision path template (leave blank for /v1/systemone, or e.g. /infer/{model})",
        )
        .required(false)
        .default_input(args.decision_path.as_deref().unwrap_or(""))
        .interact()?;
        if !dpath.trim().is_empty() {
            profile.decision_path = Some(dpath.trim().to_string());
        }
        let hpath: String =
            cliclack::input("Health check path (optional, leave blank for /v1/models)")
                .required(false)
                .default_input(args.health_path.as_deref().unwrap_or(""))
                .interact()?;
        if !hpath.trim().is_empty() {
            profile.health_path = Some(hpath.trim().to_string());
        }
        let wpath: String =
            cliclack::input("Whoami / token-info path (optional, leave blank if unused)")
                .required(false)
                .default_input(args.whoami_path.as_deref().unwrap_or(""))
                .interact()?;
        if !wpath.trim().is_empty() {
            profile.whoami_path = Some(wpath.trim().to_string());
        }
    } else {
        if let Some(p) = &args.decision_path {
            profile.decision_path = Some(p.clone());
        }
        if let Some(p) = &args.health_path {
            profile.health_path = Some(p.clone());
        }
        if let Some(p) = &args.whoami_path {
            profile.whoami_path = Some(p.clone());
        }
    }

    // 3. Scoring mode for OpenAI-compatible chat models
    if profile.protocol == ProtocolKind::OpenAiChat {
        if let Some(sm) = &args.scoring_mode {
            profile.scoring_mode = ScoringMode::parse(sm)?;
        } else {
            let mode_str: &str = cliclack::select("Scoring mode for Chat Completions")
                .initial_value(profile.scoring_mode.as_str())
                .item(
                    "json",
                    "Batched JSON structured output (recommended for OpenRouter & Ollama)",
                    "1 HTTP call per batch; works across nearly all models",
                )
                .item(
                    "logprobs",
                    "Calibrated token logprobs (recommended for vLLM & llama-server)",
                    "True token probabilities over KV-cached prefix; requires logprobs support",
                )
                .interact()?;
            profile.scoring_mode = ScoringMode::parse(mode_str)?;
            if preset.id == "openrouter" && profile.scoring_mode == ScoringMode::Logprobs {
                profile.require_parameters = true;
            }
        }
    }

    // 4. Authentication
    if let Some(auth_raw) = &args.auth_kind {
        profile.auth = AuthKind::parse(auth_raw)?;
    } else if is_custom {
        let auth_choice: &str = cliclack::select("Authentication method")
            .initial_value(profile.auth.as_str())
            .item("bearer", "Bearer token", "Authorization: Bearer <token>")
            .item("header", "Custom API key header", "e.g. x-api-key: <token>")
            .item("basic", "HTTP Basic Auth", "Username and password")
            .item("none", "No authentication", "Localhost / open endpoint")
            .interact()?;
        profile.auth = AuthKind::parse(auth_choice)?;
    }

    match profile.auth {
        AuthKind::Bearer | AuthKind::Header => {
            if profile.auth == AuthKind::Header {
                let hname: String = cliclack::input("API key header name")
                    .default_input(
                        args.header_name
                            .as_deref()
                            .or(profile.header_name.as_deref())
                            .unwrap_or("x-api-key"),
                    )
                    .interact()?;
                profile.header_name = Some(hname.trim().to_string());
            }

            let suggested_env = args
                .token_env
                .clone()
                .or_else(|| preset.token_env.clone());
            let use_env = if let Some(ref env_name) = suggested_env {
                let env_set = std::env::var(env_name)
                    .ok()
                    .is_some_and(|v| !v.trim().is_empty());
                let storage: &str = cliclack::select("How should the API key be supplied?")
                    .item(
                        "env",
                        format!("Read from environment variable `{env_name}`"),
                        if env_set {
                            "Currently set in your shell; nothing secret written to config.toml"
                        } else {
                            "No secret stored in config.toml; export the var before running grasp"
                        },
                    )
                    .item(
                        "inline",
                        "Store API key in ~/.config/grasp/config.toml (0600)",
                        "Works globally across shells and coding agents without shell exports",
                    )
                    .interact()?;
                storage == "env"
            } else {
                false
            };

            if use_env {
                profile.token_env = suggested_env;
                profile.token = None;
            } else {
                let token: String = cliclack::password("API key / Bearer token")
                    .mask('•')
                    .validate(|v: &String| {
                        if v.trim().is_empty() {
                            Err("Token cannot be empty".to_string())
                        } else {
                            Ok(())
                        }
                    })
                    .interact()?;
                profile.token = Some(token.trim().to_string());
                profile.token_env = None;
            }
        }
        AuthKind::Basic => {
            let user: String = cliclack::input("Username")
                .default_input(args.username.as_deref().unwrap_or(""))
                .validate(|v: &String| {
                    if v.trim().is_empty() {
                        Err("Username cannot be empty".to_string())
                    } else {
                        Ok(())
                    }
                })
                .interact()?;
            let pass: String = cliclack::password("Password")
                .mask('•')
                .validate(|v: &String| {
                    if v.trim().is_empty() {
                        Err("Password cannot be empty".to_string())
                    } else {
                        Ok(())
                    }
                })
                .interact()?;
            profile.username = Some(user.trim().to_string());
            profile.password = Some(pass.trim().to_string());
        }
        AuthKind::None => {}
    }

    // 5. Model selection (with live `/models` discovery when supported)
    let mut discovered: Vec<String> = Vec::new();
    if preset.discover_models && args.model.is_none() {
        let mut probe = profile.clone();
        if probe.materialize_credentials(&BTreeMap::new()).is_ok() {
            let spinner = cliclack::spinner();
            spinner.start(format!("Checking available models on {}...", probe.display_host()));
            match discover_models(&probe).await {
                Ok(models) if !models.is_empty() => {
                    spinner.stop(format!("Found {} model(s)", models.len()));
                    discovered = models;
                }
                _ => {
                    spinner.clear();
                }
            }
        }
    }

    let model: String = if !discovered.is_empty() {
        const CUSTOM_SENTINEL: &str = "__grasp_custom_model__";
        let mut sel = cliclack::select("Select model");
        for m in discovered.iter().take(25) {
            sel = sel.item(m.clone(), m.clone(), "");
        }
        sel = sel.item(
            CUSTOM_SENTINEL.to_string(),
            "Enter a custom model ID...",
            "Type any model identifier manually",
        );
        let picked: String = sel.interact()?;
        if picked == CUSTOM_SENTINEL {
            prompt_model_id(args.model.as_deref().unwrap_or(profile.model.as_str()))?
        } else {
            picked
        }
    } else {
        let fallback = args
            .model
            .as_deref()
            .unwrap_or(profile.model.as_str());
        prompt_model_id(fallback)?
    };
    profile.model = model.trim().to_string();

    for (k, v) in parse_headers(&args.headers)? {
        profile.headers.insert(k, v);
    }
    if args.require_parameters {
        profile.require_parameters = true;
    }
    if let Some(ms) = args.max_state_tokens {
        profile.max_state_tokens = ms;
    }
    if let Some(c) = args.concurrency {
        profile.max_concurrency = c;
    }
    if let Some(t) = args.timeout_ms {
        profile.timeout_ms = t;
    }

    // 6. Profile name
    let default_name = args
        .profile
        .clone()
        .unwrap_or_else(|| preset.suggested_profile_name(&profile.model));
    let profile_name: String = cliclack::input("Profile name")
        .default_input(&default_name)
        .validate(|v: &String| {
            if v.trim().is_empty() || v.chars().any(char::is_whitespace) {
                Err("Profile name must be non-empty without whitespace".to_string())
            } else {
                Ok(())
            }
        })
        .interact()?;

    Ok((profile_name.trim().to_string(), profile))
}

fn prompt_model_id(default: &str) -> Result<String> {
    let mut input = cliclack::input("Model ID");
    if !default.is_empty() {
        input = input.default_input(default);
    }
    let val: String = input
        .validate(|v: &String| {
            if v.trim().is_empty() || v.chars().any(char::is_whitespace) {
                Err("Model ID must be non-empty without whitespace".to_string())
            } else {
                Ok(())
            }
        })
        .interact()?;
    Ok(val)
}

pub async fn verify_profile(
    profile_name: &str,
    profile: &ProfileConfig,
    cancelled: Arc<AtomicBool>,
    show_host: bool,
) -> Result<String> {
    let backend = build_http_backend(profile.clone(), 10, cancelled)?;
    let evaluator = Evaluator::new(
        profile_name.to_string(),
        profile.clone(),
        "doctor".to_string(),
        backend,
        None,
        None,
    );

    let health = evaluator.health().await.ok();
    let mut questions = IndexMap::new();
    questions.insert(
        "relevant".to_string(),
        QuestionSpec::noul("Does this source implement recording an event?"),
    );
    let req = SystemOneRequest {
        model: profile.model.clone(),
        state: json!({
            "source": "export function recordEvent(event: string) { events.push(event); }"
        }),
        questions,
    };
    let resp = evaluator
        .evaluate(
            &req,
            EvalMeta {
                stage: "doctor",
                navigation: false,
            },
            || Ok(()),
        )
        .await?;
    let score = resp
        .answers
        .get("relevant")
        .and_then(|a| a.as_probability())
        .unwrap_or(0.0);
    if score <= 0.5 {
        anyhow::bail!("unexpected synthetic check score ({score:.2}); expected > 0.50");
    }
    let ms = resp
        .latency_ms
        .map(|v| format!("{v:.0} ms"))
        .unwrap_or_else(|| "n/a".into());
    let who = health
        .as_ref()
        .and_then(|h| h.whoami.as_ref())
        .and_then(|w| w.get("token_name"))
        .and_then(|s| s.as_str())
        .map(|n| format!(", token_name={n}"))
        .unwrap_or_default();
    let mode_tag = match profile.protocol {
        ProtocolKind::SystemOne => "systemone".to_string(),
        ProtocolKind::OpenAiChat => format!("openai-chat/{}", profile.scoring_mode.as_str()),
    };
    let host_label = if show_host {
        profile.display_host()
    } else {
        profile.display_host_masked()
    };
    Ok(format!(
        "host={host_label}, protocol={mode_tag}, model={}, score={score:.2}, latency={ms}{who}",
        profile.model
    ))
}
