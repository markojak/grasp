use crate::cache::{CacheNamespace, EvaluationCache};
use crate::config::{AuthKind, ProfileConfig, ProtocolKind, MAX_ALLOWED_CONCURRENCY};
use crate::openai_chat::OpenAiChatBackend;
use crate::prompts::prompt_fingerprint;
use crate::protocol::{AnswerValue, SystemOneRequest, SystemOneResponse};
use crate::trace::{ReplayStore, TraceRecord, TraceRecorder};
use crate::types::IssueCount;
use async_trait::async_trait;
use base64::Engine;
use indexmap::IndexMap;
use reqwest::header::{AUTHORIZATION, CONTENT_TYPE, HeaderMap, HeaderName, HeaderValue};
use serde_json::Value;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use thiserror::Error;
use tokio::sync::Semaphore;

pub const PROMPT_VERSION: &str = "grasp-v1";
pub const PARSER_VERSION: &str = "tree-sitter-0.25-ts-js-rs-py-go-astro";

#[derive(Debug, Error)]
#[non_exhaustive]
pub enum EvalError {
    #[error("cannot open search root `{path}`: {message}")]
    InvalidRoot { path: String, message: String },
    #[error("authentication failed (HTTP {status}): {message}")]
    Authentication { status: u16, message: String },
    #[error("inference endpoint is offline: {0}")]
    EndpointOffline(String),
    #[error("request limit reached")]
    RequestLimit,
    #[error("evaluation cancelled")]
    Cancelled,
    #[error("source changed before evaluation")]
    SourceInvalid,
    #[error("payload exceeds model context limit (HTTP {status}): {message}")]
    PayloadTooLarge { status: u16, message: String },
    #[error("provider error{}: {message}", status.map(|s| format!(" (HTTP {s})")).unwrap_or_default())]
    Provider {
        status: Option<u16>,
        message: String,
        split_eligible: bool,
    },
}

impl EvalError {
    pub fn kind_str(&self) -> &'static str {
        match self {
            EvalError::InvalidRoot { .. } => "invalid-root",
            EvalError::Authentication { .. } => "authentication",
            EvalError::EndpointOffline(_) => "endpoint_offline",
            EvalError::RequestLimit => "request-limit",
            EvalError::Cancelled => "cancelled",
            EvalError::SourceInvalid => "source-invalid",
            EvalError::PayloadTooLarge { .. } => "payload-too-large",
            EvalError::Provider { .. } => "provider",
        }
    }

    pub fn is_split_eligible(&self) -> bool {
        match self {
            EvalError::PayloadTooLarge { .. } | EvalError::SourceInvalid => true,
            EvalError::Provider { split_eligible, .. } => *split_eligible,
            _ => false,
        }
    }

    pub fn is_terminal(&self) -> bool {
        matches!(
            self,
            EvalError::Authentication { .. }
                | EvalError::EndpointOffline(_)
                | EvalError::RequestLimit
                | EvalError::Cancelled
        )
    }
}

#[derive(Debug, Clone)]
pub struct HealthInfo {
    pub status_code: u16,
    pub body: Value,
    pub whoami: Option<Value>,
}

#[derive(Debug, Clone, Copy)]
pub struct EvalMeta<'a> {
    pub stage: &'a str,
    pub navigation: bool,
}

#[async_trait]
pub trait DecisionBackend: Send + Sync {
    async fn send(
        &self,
        request: &SystemOneRequest,
        navigation: bool,
    ) -> Result<(SystemOneResponse, u16), EvalError>;

    async fn health(&self) -> Result<HealthInfo, EvalError>;
}

struct RateLimiterState {
    timestamps: VecDeque<Instant>,
    last_start: Option<Instant>,
    cooldown_until: Option<Instant>,
}

pub(crate) struct RateLimiter {
    max_per_sec: f64,
    state: Mutex<RateLimiterState>,
}

impl RateLimiter {
    pub(crate) fn new(max_per_sec: f64) -> Self {
        let rate = if max_per_sec.is_finite() && max_per_sec > 0.0 {
            max_per_sec
        } else {
            1.0
        };
        Self {
            max_per_sec: rate,
            state: Mutex::new(RateLimiterState {
                timestamps: VecDeque::new(),
                last_start: None,
                cooldown_until: None,
            }),
        }
    }

    pub(crate) fn set_cooldown(&self, duration: Duration) {
        let target = Instant::now() + duration;
        if let Ok(mut guard) = self.state.lock() {
            let replace = match guard.cooldown_until {
                Some(existing) => target > existing,
                None => true,
            };
            if replace {
                guard.cooldown_until = Some(target);
            }
        }
    }

    /// Atomically reserve a rate-limit slot under one lock. Returns `Duration::ZERO` once a slot
    /// has been reserved, or a non-zero wait duration when the caller should sleep and retry.
    /// Supports both fractional (< 1.0 rps) pacing via minimum inter-request spacing and >= 1 rps
    /// sliding-window caps without race bursts.
    pub(crate) fn try_reserve(&self) -> Duration {
        let now = Instant::now();
        let Ok(mut guard) = self.state.lock() else {
            return Duration::ZERO;
        };
        if let Some(until) = guard.cooldown_until
            && until > now
        {
            return until - now;
        }
        if self.max_per_sec < 1.0 {
            let spacing = Duration::from_secs_f64((1.0 / self.max_per_sec).min(60.0));
            if let Some(last) = guard.last_start {
                let release = last + spacing;
                if release > now {
                    return release - now;
                }
            }
            guard.last_start = Some(now);
            return Duration::ZERO;
        }

        let window = Duration::from_secs(1);
        while let Some(&front) = guard.timestamps.front() {
            if now.saturating_duration_since(front) >= window {
                guard.timestamps.pop_front();
            } else {
                break;
            }
        }
        let cap = self.max_per_sec.floor().max(1.0) as usize;
        if guard.timestamps.len() >= cap
            && let Some(&oldest) = guard.timestamps.front()
        {
            let release = oldest + window;
            if release > now {
                return release - now;
            }
        }
        guard.timestamps.push_back(now);
        guard.last_start = Some(now);
        Duration::ZERO
    }
}

pub(crate) async fn wait_cancellable<T>(
    cancelled: &AtomicBool,
    fut: impl std::future::Future<Output = T>,
) -> Result<T, EvalError> {
    if cancelled.load(Ordering::Relaxed) {
        return Err(EvalError::Cancelled);
    }
    tokio::pin!(fut);
    let mut tick = tokio::time::interval(Duration::from_millis(50));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    // Consume the immediate first tick so fast futures resolve without polling delay.
    tick.tick().await;
    loop {
        tokio::select! {
            biased;
            res = &mut fut => return Ok(res),
            _ = tick.tick() => {
                if cancelled.load(Ordering::Relaxed) {
                    return Err(EvalError::Cancelled);
                }
            }
        }
    }
}

pub(crate) fn build_http_client(timeout_ms: u64) -> Result<reqwest::Client, EvalError> {
    reqwest::Client::builder()
        .timeout(Duration::from_millis(timeout_ms))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|e| EvalError::Provider {
            status: None,
            message: format!("failed to build HTTP client: {e}"),
            split_eligible: false,
        })
}

pub(crate) fn build_auth_headers(profile: &ProfileConfig) -> Result<HeaderMap, EvalError> {
    let mut headers = HeaderMap::new();
    headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    for (k, v) in &profile.headers {
        let name = HeaderName::from_bytes(k.as_bytes()).map_err(|_| EvalError::Provider {
            status: None,
            message: format!("invalid custom header name `{k}`"),
            split_eligible: false,
        })?;
        let val = HeaderValue::from_str(v).map_err(|_| EvalError::Provider {
            status: None,
            message: format!("invalid custom header value for `{k}`"),
            split_eligible: false,
        })?;
        headers.insert(name, val);
    }
    match profile.auth {
        AuthKind::Bearer => {
            let token = profile.token.as_deref().unwrap_or("");
            let val = HeaderValue::from_str(&format!("Bearer {token}")).map_err(|_| {
                EvalError::Authentication {
                    status: 401,
                    message: "invalid characters in bearer token".into(),
                }
            })?;
            headers.insert(AUTHORIZATION, val);
        }
        AuthKind::Basic => {
            let u = profile.username.as_deref().unwrap_or("");
            let p = profile.password.as_deref().unwrap_or("");
            let encoded = base64::engine::general_purpose::STANDARD.encode(format!("{u}:{p}"));
            let val = HeaderValue::from_str(&format!("Basic {encoded}")).map_err(|_| {
                EvalError::Authentication {
                    status: 401,
                    message: "invalid characters in basic auth credentials".into(),
                }
            })?;
            headers.insert(AUTHORIZATION, val);
        }
        AuthKind::Header => {
            let raw_name = profile
                .header_name
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("x-api-key");
            let name =
                HeaderName::from_bytes(raw_name.as_bytes()).map_err(|_| EvalError::Authentication {
                    status: 401,
                    message: format!("invalid auth header name `{raw_name}`"),
                })?;
            let token = profile.token.as_deref().unwrap_or("");
            let val = HeaderValue::from_str(token).map_err(|_| EvalError::Authentication {
                status: 401,
                message: "invalid characters in API key header value".into(),
            })?;
            headers.insert(name, val);
        }
        AuthKind::None => {}
    }
    Ok(headers)
}

pub(crate) fn redact_text(profile: &ProfileConfig, text: &str) -> String {
    let mut out = text
        .chars()
        .filter(|c| !c.is_control() || *c == ' ')
        .collect::<String>();
    for secret in profile.secret_values() {
        if !secret.is_empty() {
            out = out.replace(&secret, "[redacted]");
        }
    }
    if out.len() > 500 {
        let mut cut = 500;
        while cut > 0 && !out.is_char_boundary(cut) {
            cut -= 1;
        }
        out.truncate(cut);
    }
    out.trim().to_string()
}

pub(crate) fn format_reqwest_error(profile: &ProfileConfig, err: reqwest::Error) -> String {
    let clean = err.without_url();
    let mut msg = clean.to_string();
    let mut src = std::error::Error::source(&clean);
    while let Some(s) = src {
        msg.push_str(": ");
        msg.push_str(&s.to_string());
        src = s.source();
    }
    if !profile.base_url.is_empty() {
        msg = msg.replace(&profile.base_url, "[endpoint]");
    }
    redact_text(profile, &msg)
}

pub(crate) fn is_auth_forbidden(body: &str) -> bool {
    let lower = body.to_ascii_lowercase();
    let looks_moderation = lower.contains("moderation")
        || lower.contains("content_filter")
        || lower.contains("content filter")
        || lower.contains("flagged")
        || lower.contains("safety")
        || lower.contains("policy violation");
    if looks_moderation {
        return false;
    }
    lower.is_empty()
        || lower.contains("auth")
        || lower.contains("token")
        || lower.contains("key")
        || lower.contains("credential")
        || lower.contains("forbidden")
        || lower.contains("unauthorized")
        || lower.contains("permission")
        || lower.contains("access denied")
        || lower.contains("invalid")
}

pub(crate) fn extract_error_message(profile: &ProfileConfig, body: &str) -> String {
    if let Ok(v) = serde_json::from_str::<Value>(body) {
        for key in ["message", "detail", "error"] {
            if let Some(s) = v.get(key).and_then(Value::as_str) {
                return redact_text(profile, s);
            }
            if let Some(s) = v
                .get(key)
                .and_then(|o| o.get("message"))
                .and_then(Value::as_str)
            {
                return redact_text(profile, s);
            }
        }
    }
    redact_text(profile, body)
}

pub(crate) fn is_context_length_error(status: u16, body: &str) -> bool {
    if status == 413 {
        return true;
    }
    if status != 400 && status != 422 {
        return false;
    }
    let lower = body.to_ascii_lowercase();
    [
        "max_tokens_exceeded",
        "context_length_exceeded",
        "maximum context length",
        "exceeds the available context",
        "exceeds context",
        "state exceeds",
        "branch too long",
        "too many tokens",
        "prompt is too long",
        "input is too long",
        "token limit",
        "context window",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
}

pub(crate) async fn fetch_health(
    client: &reqwest::Client,
    profile: &ProfileConfig,
) -> Result<HealthInfo, EvalError> {
    let headers = build_auth_headers(profile)?;
    let url = profile.health_url();
    let resp = client
        .get(&url)
        .headers(headers.clone())
        .send()
        .await
        .map_err(|e| EvalError::Provider {
            status: None,
            message: format_reqwest_error(profile, e),
            split_eligible: false,
        })?;
    let status = resp.status().as_u16();
    let text = resp.text().await.unwrap_or_default();
    if status == 401 || status == 403 {
        return Err(EvalError::Authentication {
            status,
            message: extract_error_message(profile, &text),
        });
    }
    let body = serde_json::from_str::<Value>(&text)
        .unwrap_or_else(|_| Value::String(redact_text(profile, &text)));
    let whoami = if let Some(wurl) = profile.whoami_url() {
        match client.get(&wurl).headers(headers).send().await {
            Ok(wr) if wr.status().is_success() => wr.json::<Value>().await.ok(),
            _ => None,
        }
    } else {
        None
    };
    Ok(HealthInfo {
        status_code: status,
        body,
        whoami,
    })
}

/// Probe `GET {models_url}` to discover available model IDs on local servers (Ollama,
/// llama-server, vLLM, LM Studio) or hosted endpoints (TypeSafe AI, OpenAI, OpenRouter).
pub async fn discover_models(profile: &ProfileConfig) -> Result<Vec<String>, EvalError> {
    let client = build_http_client(5_000)?;
    let headers = build_auth_headers(profile)?;
    let url = profile.models_url();
    let resp = client
        .get(&url)
        .headers(headers)
        .send()
        .await
        .map_err(|e| EvalError::Provider {
            status: None,
            message: format_reqwest_error(profile, e),
            split_eligible: false,
        })?;
    let status = resp.status().as_u16();
    let text = resp.text().await.unwrap_or_default();
    if status == 401 || status == 403 {
        return Err(EvalError::Authentication {
            status,
            message: extract_error_message(profile, &text),
        });
    }
    if !(200..300).contains(&status) {
        return Err(EvalError::Provider {
            status: Some(status),
            message: extract_error_message(profile, &text),
            split_eligible: false,
        });
    }
    let body: Value = serde_json::from_str(&text).map_err(|e| EvalError::Provider {
        status: Some(status),
        message: format!("invalid models response JSON: {e}"),
        split_eligible: false,
    })?;

    let mut out = Vec::new();
    let mut push_unique = |id: &str| {
        let trimmed = id.trim();
        if !trimmed.is_empty() && !out.iter().any(|existing| existing == trimmed) {
            out.push(trimmed.to_string());
        }
    };

    if let Some(arr) = body.get("data").and_then(Value::as_array) {
        for item in arr {
            if let Some(id) = item
                .get("id")
                .or_else(|| item.get("name"))
                .and_then(Value::as_str)
            {
                push_unique(id);
            }
        }
    }
    if let Some(arr) = body.get("models").and_then(Value::as_array) {
        for item in arr {
            if let Some(id) = item
                .get("name")
                .or_else(|| item.get("id"))
                .and_then(Value::as_str)
            {
                push_unique(id);
            }
        }
    }
    Ok(out)
}

/// Shared HTTP transport with bounded concurrency, atomic rate limiting, Ctrl-C cancellation,
/// retry/backoff on transient 429/5xx errors, and logical request-limit accounting.
pub(crate) struct HttpTransport {
    pub(crate) client: reqwest::Client,
    pub(crate) profile: ProfileConfig,
    semaphore: Semaphore,
    limiter: RateLimiter,
    request_limit: usize,
    logical_requests: AtomicUsize,
    auth_failed: AtomicBool,
    cancelled: Arc<AtomicBool>,
}

impl HttpTransport {
    pub(crate) fn new(
        profile: ProfileConfig,
        request_limit: usize,
        cancelled: Arc<AtomicBool>,
    ) -> Result<Self, EvalError> {
        let client = build_http_client(profile.timeout_ms)?;
        let concurrency = profile.max_concurrency.clamp(1, MAX_ALLOWED_CONCURRENCY);
        let rps = profile.requests_per_sec;
        Ok(Self {
            client,
            profile,
            semaphore: Semaphore::new(concurrency),
            limiter: RateLimiter::new(rps),
            request_limit,
            logical_requests: AtomicUsize::new(0),
            auth_failed: AtomicBool::new(false),
            cancelled,
        })
    }

    pub(crate) fn assert_active(&self) -> Result<(), EvalError> {
        if self.cancelled.load(Ordering::Relaxed) {
            return Err(EvalError::Cancelled);
        }
        if self.auth_failed.load(Ordering::Relaxed) {
            return Err(EvalError::Authentication {
                status: 401,
                message: "earlier request failed authentication".into(),
            });
        }
        Ok(())
    }

    /// Charge one logical evaluation call against `--max-requests`.
    pub(crate) fn charge_logical_request(&self) -> Result<(), EvalError> {
        self.assert_active()?;
        let prev = self.logical_requests.fetch_add(1, Ordering::Relaxed);
        if prev >= self.request_limit {
            return Err(EvalError::RequestLimit);
        }
        Ok(())
    }

    /// Send a JSON POST request with bounded concurrency, atomic rate limiting, instant Ctrl-C
    /// abort, and retries on 429/408/5xx/transient transport errors. Returns `(status, body)`.
    pub(crate) async fn post_json<T: serde::Serialize + ?Sized>(
        &self,
        payload: &T,
        navigation: bool,
        multiple: bool,
    ) -> Result<(u16, String), EvalError> {
        self.assert_active()?;
        let max_attempts = if navigation && multiple { 2 } else { 3 };
        let url = self.profile.decision_url();
        let headers = build_auth_headers(&self.profile)?;

        for attempt in 0..max_attempts {
            self.assert_active()?;
            let _permit = wait_cancellable(&self.cancelled, self.semaphore.acquire())
                .await?
                .map_err(|_| EvalError::Cancelled)?;

            loop {
                self.assert_active()?;
                let wait = self.limiter.try_reserve();
                if wait.is_zero() {
                    break;
                }
                wait_cancellable(
                    &self.cancelled,
                    tokio::time::sleep(wait.min(Duration::from_secs(10))),
                )
                .await?;
            }

            let resp = wait_cancellable(
                &self.cancelled,
                self.client
                    .post(&url)
                    .headers(headers.clone())
                    .json(payload)
                    .send(),
            )
            .await?;

            match resp {
                Ok(r) => {
                    let status = r.status().as_u16();
                    let retry_after = r
                        .headers()
                        .get("retry-after")
                        .and_then(|v| v.to_str().ok())
                        .and_then(|s| s.parse::<u64>().ok());
                    let body = wait_cancellable(&self.cancelled, r.text())
                        .await?
                        .unwrap_or_default();

                    if status == 200 {
                        return Ok((status, body));
                    }

                    let msg = extract_error_message(&self.profile, &body);
                    if status == 401 {
                        self.auth_failed.store(true, Ordering::Relaxed);
                        return Err(EvalError::Authentication {
                            status,
                            message: msg,
                        });
                    }
                    if status == 403 {
                        if is_auth_forbidden(&body) {
                            self.auth_failed.store(true, Ordering::Relaxed);
                            return Err(EvalError::Authentication {
                                status,
                                message: msg,
                            });
                        }
                        return Err(EvalError::Provider {
                            status: Some(403),
                            message: msg,
                            split_eligible: false,
                        });
                    }
                    if status == 409 {
                        return Err(EvalError::EndpointOffline(msg));
                    }
                    if is_context_length_error(status, &body) {
                        return Err(EvalError::PayloadTooLarge {
                            status,
                            message: msg,
                        });
                    }
                    if status == 429 {
                        let backoff_ms = retry_after
                            .map(|s| s.saturating_mul(1000))
                            .unwrap_or_else(|| 400 * (1u64 << attempt.min(4)));
                        self.limiter
                            .set_cooldown(Duration::from_millis(backoff_ms.min(15_000)));
                        if attempt + 1 < max_attempts {
                            continue;
                        }
                        return Err(EvalError::Provider {
                            status: Some(429),
                            message: format!("rate limited: {msg}"),
                            split_eligible: false,
                        });
                    }
                    let transient = status == 408 || (500..=599).contains(&status);
                    if transient && attempt + 1 < max_attempts {
                        let backoff_ms = 300 * (1u64 << attempt.min(3));
                        wait_cancellable(
                            &self.cancelled,
                            tokio::time::sleep(Duration::from_millis(backoff_ms)),
                        )
                        .await?;
                        continue;
                    }
                    return Err(EvalError::Provider {
                        status: Some(status),
                        message: msg,
                        split_eligible: navigation && multiple && transient,
                    });
                }
                Err(err) => {
                    let transient = err.is_timeout() || err.is_connect() || err.is_request();
                    if transient && attempt + 1 < max_attempts {
                        wait_cancellable(
                            &self.cancelled,
                            tokio::time::sleep(Duration::from_millis(300 * (1u64 << attempt.min(3)))),
                        )
                        .await?;
                        continue;
                    }
                    return Err(EvalError::Provider {
                        status: None,
                        message: format_reqwest_error(&self.profile, err),
                        split_eligible: navigation && multiple && transient,
                    });
                }
            }
        }
        Err(EvalError::Provider {
            status: None,
            message: "exhausted retries".into(),
            split_eligible: navigation && multiple,
        })
    }

    pub(crate) async fn health(&self) -> Result<HealthInfo, EvalError> {
        wait_cancellable(&self.cancelled, fetch_health(&self.client, &self.profile)).await?
    }
}

pub struct SystemOneHttpBackend {
    transport: HttpTransport,
}

impl SystemOneHttpBackend {
    pub fn new(
        profile: ProfileConfig,
        request_limit: usize,
        cancelled: Arc<AtomicBool>,
    ) -> Result<Self, EvalError> {
        Ok(Self {
            transport: HttpTransport::new(profile, request_limit, cancelled)?,
        })
    }
}

#[async_trait]
impl DecisionBackend for SystemOneHttpBackend {
    async fn send(
        &self,
        request: &SystemOneRequest,
        navigation: bool,
    ) -> Result<(SystemOneResponse, u16), EvalError> {
        self.transport.charge_logical_request()?;
        let multiple = request.questions.len() > 1;
        let (status, body) = self.transport.post_json(request, navigation, multiple).await?;
        let parsed: SystemOneResponse =
            serde_json::from_str(&body).map_err(|e| EvalError::Provider {
                status: Some(status),
                message: format!("malformed response JSON: {e}"),
                split_eligible: false,
            })?;
        if parsed.answers.len() != request.questions.len()
            || !request
                .questions
                .keys()
                .all(|k| parsed.answers.get(k).is_some_and(AnswerValue::validate))
        {
            return Err(EvalError::Provider {
                status: Some(status),
                message: "incomplete or out-of-range answers from model".into(),
                split_eligible: false,
            });
        }
        Ok((parsed, status))
    }

    async fn health(&self) -> Result<HealthInfo, EvalError> {
        self.transport.health().await
    }
}

/// Construct the appropriate HTTP decision backend for the given profile protocol.
pub fn build_http_backend(
    profile: ProfileConfig,
    request_limit: usize,
    cancelled: Arc<AtomicBool>,
) -> Result<Arc<dyn DecisionBackend>, EvalError> {
    match profile.protocol {
        ProtocolKind::SystemOne => Ok(Arc::new(SystemOneHttpBackend::new(
            profile,
            request_limit,
            cancelled,
        )?)),
        ProtocolKind::OpenAiChat => Ok(Arc::new(OpenAiChatBackend::new(
            profile,
            request_limit,
            cancelled,
        )?)),
    }
}

pub struct ReplayBackend {
    store: ReplayStore,
    namespace: CacheNamespace,
}

impl ReplayBackend {
    pub fn new(store: ReplayStore, namespace: CacheNamespace) -> Self {
        Self { store, namespace }
    }
}

#[async_trait]
impl DecisionBackend for ReplayBackend {
    async fn send(
        &self,
        request: &SystemOneRequest,
        _navigation: bool,
    ) -> Result<(SystemOneResponse, u16), EvalError> {
        let hash = EvaluationCache::request_hash(&self.namespace, request);
        self.store
            .lookup(&hash, request)
            .map(|resp| (resp, 200))
            .ok_or_else(|| EvalError::Provider {
                status: Some(404),
                message: format!("replay miss for request hash {hash}"),
                split_eligible: false,
            })
    }

    async fn health(&self) -> Result<HealthInfo, EvalError> {
        Ok(HealthInfo {
            status_code: 200,
            body: serde_json::json!({ "replay": true, "entries": self.store.len() }),
            whoami: None,
        })
    }
}

#[derive(Debug, Clone, Default)]
pub struct EvaluatorMetrics {
    pub requests: usize,
    pub cache_hits: usize,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub server_ms: u64,
    pub cache_issues: Vec<IssueCount>,
}

/// High-level evaluator combining transport, disk cache, JSONL tracing, and freshness checks.
pub struct Evaluator {
    profile_name: String,
    profile: ProfileConfig,
    namespace: CacheNamespace,
    backend: Arc<dyn DecisionBackend>,
    cache: Option<Arc<EvaluationCache>>,
    trace: Option<Arc<TraceRecorder>>,
    requests: AtomicUsize,
    cache_hits: AtomicUsize,
    input_tokens: AtomicU64,
    output_tokens: AtomicU64,
    server_ms: AtomicU64,
    phase: std::sync::atomic::AtomicU8,
    max_requests: usize,
}

pub const PHASE_INDEXING: u8 = 0;
pub const PHASE_DISCOVERING: u8 = 1;
pub const PHASE_ASSESSING: u8 = 2;
pub const PHASE_SELECTING: u8 = 3;
pub const PHASE_FINALIZING: u8 = 4;

/// Build the canonical cache namespace shared by live evaluation and offline trace replay.
pub fn cache_namespace_for_profile(
    profile: &ProfileConfig,
    policy_version: String,
) -> CacheNamespace {
    CacheNamespace {
        protocol: profile.protocol.as_str().to_string(),
        scoring_mode: profile.scoring_mode.as_str().to_string(),
        endpoint: profile.decision_url(),
        model: profile.model.clone(),
        policy_version,
        prompt_version: format!(
            "{PROMPT_VERSION}-{:?}-{}",
            profile.prompt_mode,
            prompt_fingerprint(profile.prompt_mode)
        ),
        parser_version: PARSER_VERSION.to_string(),
    }
}

impl Evaluator {
    pub fn new(
        profile_name: String,
        profile: ProfileConfig,
        policy_version: String,
        backend: Arc<dyn DecisionBackend>,
        cache: Option<Arc<EvaluationCache>>,
        trace: Option<Arc<TraceRecorder>>,
    ) -> Self {
        let namespace = cache_namespace_for_profile(&profile, policy_version);
        Self {
            profile_name,
            profile,
            namespace,
            backend,
            cache,
            trace,
            requests: AtomicUsize::new(0),
            cache_hits: AtomicUsize::new(0),
            input_tokens: AtomicU64::new(0),
            output_tokens: AtomicU64::new(0),
            server_ms: AtomicU64::new(0),
            phase: std::sync::atomic::AtomicU8::new(PHASE_INDEXING),
            max_requests: 1_000,
        }
    }

    pub fn with_max_requests(mut self, max_requests: usize) -> Self {
        self.max_requests = max_requests.max(1);
        self
    }

    pub fn max_requests(&self) -> usize {
        self.max_requests
    }

    pub fn set_phase(&self, phase: u8) {
        self.phase.store(phase, Ordering::Relaxed);
    }

    pub fn phase_label(&self) -> &'static str {
        match self.phase.load(Ordering::Relaxed) {
            PHASE_INDEXING => "indexing",
            PHASE_DISCOVERING => "discovering",
            PHASE_ASSESSING => "assessing",
            PHASE_SELECTING => "selecting",
            PHASE_FINALIZING => "finalizing",
            _ => "working",
        }
    }

    pub fn profile(&self) -> &ProfileConfig {
        &self.profile
    }

    pub fn profile_name(&self) -> &str {
        &self.profile_name
    }

    pub fn namespace(&self) -> &CacheNamespace {
        &self.namespace
    }

    pub async fn health(&self) -> Result<HealthInfo, EvalError> {
        self.backend.health().await
    }

    pub async fn evaluate<F>(
        &self,
        request: &SystemOneRequest,
        meta: EvalMeta<'_>,
        before_attempt: F,
    ) -> Result<SystemOneResponse, EvalError>
    where
        F: Fn() -> Result<(), EvalError>,
    {
        let hash = EvaluationCache::request_hash(&self.namespace, request);
        let started = Instant::now();

        if let Some(cache) = &self.cache
            && let Some(entry) = cache.get(&hash)
            && entry.answers.len() == request.questions.len()
            && request.questions.keys().all(|k| entry.answers.contains_key(k))
        {
            before_attempt()?;
            self.cache_hits.fetch_add(1, Ordering::Relaxed);
            let resp = SystemOneResponse {
                model: Some(self.profile.model.clone()),
                answers: entry.answers,
                usage: entry.usage,
                latency_ms: Some(0.0),
                prefix_cache_hit: Some(true),
            };
            if let Some(trace) = &self.trace {
                trace.record(TraceRecord {
                    stage: meta.stage,
                    profile: &self.profile_name,
                    model: &self.profile.model,
                    cache_hit: true,
                    request_hash: hash,
                    request,
                    response: Some(&resp),
                    http_status: Some(200),
                    error: None,
                    wall_ms: started.elapsed().as_millis() as u64,
                });
            }
            return Ok(resp);
        }

        before_attempt()?;
        match self.backend.send(request, meta.navigation).await {
            Ok((resp, status)) => {
                self.requests.fetch_add(1, Ordering::Relaxed);
                if let Some(usage) = &resp.usage {
                    if let Some(inp) = usage.input_tokens {
                        self.input_tokens.fetch_add(inp, Ordering::Relaxed);
                    }
                    if let Some(out) = usage.output_tokens {
                        self.output_tokens.fetch_add(out, Ordering::Relaxed);
                    }
                }
                if let Some(ms) = resp.latency_ms {
                    self.server_ms
                        .fetch_add(ms.max(0.0).round() as u64, Ordering::Relaxed);
                }
                if let Some(cache) = &self.cache {
                    cache.put(&hash, &resp.answers, resp.usage.as_ref());
                }
                if let Some(trace) = &self.trace {
                    trace.record(TraceRecord {
                        stage: meta.stage,
                        profile: &self.profile_name,
                        model: &self.profile.model,
                        cache_hit: false,
                        request_hash: hash,
                        request,
                        response: Some(&resp),
                        http_status: Some(status),
                        error: None,
                        wall_ms: started.elapsed().as_millis() as u64,
                    });
                }
                Ok(resp)
            }
            Err(err) => {
                // Only count requests that actually received an HTTP response from the provider
                // (avoid reporting e.g. "16 model calls, 0 input tokens" on local DNS failures).
                let got_http_status = matches!(
                    err,
                    EvalError::Authentication { .. }
                        | EvalError::PayloadTooLarge { .. }
                        | EvalError::EndpointOffline(_)
                        | EvalError::Provider { status: Some(_), .. }
                );
                if got_http_status {
                    self.requests.fetch_add(1, Ordering::Relaxed);
                }
                if let Some(trace) = &self.trace {
                    let status = match &err {
                        EvalError::Authentication { status, .. } => Some(*status),
                        EvalError::PayloadTooLarge { status, .. } => Some(*status),
                        EvalError::EndpointOffline(_) => Some(409),
                        EvalError::Provider { status, .. } => *status,
                        _ => None,
                    };
                    trace.record(TraceRecord {
                        stage: meta.stage,
                        profile: &self.profile_name,
                        model: &self.profile.model,
                        cache_hit: false,
                        request_hash: hash,
                        request,
                        response: None,
                        http_status: status,
                        error: Some(err.to_string()),
                        wall_ms: started.elapsed().as_millis() as u64,
                    });
                }
                Err(err)
            }
        }
    }

    pub async fn evaluate_scores<F>(
        &self,
        request: &SystemOneRequest,
        meta: EvalMeta<'_>,
        before_attempt: F,
    ) -> Result<IndexMap<String, f64>, EvalError>
    where
        F: Fn() -> Result<(), EvalError>,
    {
        let resp = self.evaluate(request, meta, before_attempt).await?;
        let mut scores = IndexMap::with_capacity(request.questions.len());
        for key in request.questions.keys() {
            let p = resp
                .answers
                .get(key)
                .and_then(AnswerValue::as_normalized_score)
                .ok_or_else(|| EvalError::Provider {
                    status: Some(200),
                    message: format!("missing or invalid score/noul answer for `{key}`"),
                    split_eligible: false,
                })?;
            scores.insert(key.clone(), p);
        }
        Ok(scores)
    }

    pub async fn evaluate_noul<F>(
        &self,
        request: &SystemOneRequest,
        meta: EvalMeta<'_>,
        before_attempt: F,
    ) -> Result<IndexMap<String, f64>, EvalError>
    where
        F: Fn() -> Result<(), EvalError>,
    {
        let resp = self.evaluate(request, meta, before_attempt).await?;
        let mut scores = IndexMap::with_capacity(request.questions.len());
        for key in request.questions.keys() {
            let p = resp
                .answers
                .get(key)
                .and_then(AnswerValue::as_probability)
                .ok_or_else(|| EvalError::Provider {
                    status: Some(200),
                    message: format!("missing or invalid noul probability for `{key}`"),
                    split_eligible: false,
                })?;
            scores.insert(key.clone(), p);
        }
        Ok(scores)
    }

    pub fn metrics(&self) -> EvaluatorMetrics {
        let mut cache_issues = self
            .cache
            .as_ref()
            .map(|c| c.stats().2)
            .unwrap_or_default();
        if let Some(trace) = &self.trace {
            let errs = trace.write_errors();
            if errs > 0 {
                cache_issues.push(IssueCount {
                    kind: "trace_write".to_string(),
                    count: errs,
                });
            }
        }
        EvaluatorMetrics {
            requests: self.requests.load(Ordering::Relaxed),
            cache_hits: self.cache_hits.load(Ordering::Relaxed),
            input_tokens: self.input_tokens.load(Ordering::Relaxed),
            output_tokens: self.output_tokens.load(Ordering::Relaxed),
            server_ms: self.server_ms.load(Ordering::Relaxed),
            cache_issues,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::QuestionSpec;
    use serde_json::json;
    use wiremock::matchers::{header, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    #[tokio::test]
    async fn custom_route_systemone_gateway_handles_200_422_409_and_whoami() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/infer/12b"))
            .and(header("authorization", "Bearer secret-tok"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "model": "12b",
                "answers": { "q0": { "type": "noul", "noul": 0.77 } },
                "usage": { "input_tokens": 120, "output_tokens": 10 },
                "latency_ms": 210.5
            })))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/inference"))
            .and(header("authorization", "Bearer secret-tok"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "ok": true,
                "status": "InService"
            })))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/infer/whoami"))
            .and(header("authorization", "Bearer secret-tok"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "ok": true,
                "token_name": "dev-token-12b"
            })))
            .mount(&server)
            .await;

        let mut profile = ProfileConfig::systemone_default(
            server.uri(),
            "12b".into(),
            AuthKind::Bearer,
            Some("secret-tok".into()),
            None,
            None,
        );
        profile.decision_path = Some("/infer/{model}".into());
        profile.health_path = Some("/inference".into());
        profile.whoami_path = Some("/infer/whoami".into());

        let backend = SystemOneHttpBackend::new(
            profile.clone(),
            100,
            Arc::new(AtomicBool::new(false)),
        )
        .unwrap();
        let mut qs = IndexMap::new();
        qs.insert("q0".into(), QuestionSpec::noul("relevant?"));
        let req = SystemOneRequest {
            model: "12b".into(),
            state: json!({"source": "fn main() {}"}),
            questions: qs,
        };
        let (resp, status) = backend.send(&req, true).await.unwrap();
        assert_eq!(status, 200);
        assert_eq!(resp.answers["q0"].as_probability(), Some(0.77));

        let health = backend.health().await.unwrap();
        assert_eq!(health.status_code, 200);
        assert_eq!(
            health.whoami.unwrap()["token_name"].as_str(),
            Some("dev-token-12b")
        );

        let server2 = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/infer/12b"))
            .respond_with(
                ResponseTemplate::new(422)
                    .set_body_json(json!({"detail": "state exceeds 8192 tokens"})),
            )
            .mount(&server2)
            .await;
        let mut p2 = profile.clone();
        p2.base_url = server2.uri();
        let b2 = SystemOneHttpBackend::new(p2, 100, Arc::new(AtomicBool::new(false))).unwrap();
        let err = b2.send(&req, true).await.unwrap_err();
        assert!(matches!(err, EvalError::PayloadTooLarge { status: 422, .. }));
        assert!(err.is_split_eligible());

        let server3 = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/infer/12b"))
            .respond_with(
                ResponseTemplate::new(409).set_body_json(json!({"detail": "endpoint_offline"})),
            )
            .mount(&server3)
            .await;
        let mut p3 = profile;
        p3.base_url = server3.uri();
        let b3 = SystemOneHttpBackend::new(p3, 100, Arc::new(AtomicBool::new(false))).unwrap();
        let err3 = b3.send(&req, true).await.unwrap_err();
        assert!(matches!(err3, EvalError::EndpointOffline(_)));
        assert!(err3.is_terminal());
    }

    #[tokio::test]
    async fn typesafe_systemone_handles_400_max_tokens_exceeded_as_split_eligible() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/systemone"))
            .and(header("authorization", "Bearer ts-key"))
            .respond_with(
                ResponseTemplate::new(400).set_body_json(json!({
                    "error": { "code": "max_tokens_exceeded", "message": "max_tokens_exceeded: request exceeds 64k context" }
                })),
            )
            .mount(&server)
            .await;

        let mut profile = ProfileConfig::typesafe_default("jev-latest".into(), Some("ts-key".into()), None);
        profile.base_url = format!("{}/v1", server.uri());
        let backend = SystemOneHttpBackend::new(profile, 100, Arc::new(AtomicBool::new(false))).unwrap();

        let mut qs = IndexMap::new();
        qs.insert("q0".into(), QuestionSpec::noul("relevant?"));
        let req = SystemOneRequest {
            model: "jev-latest".into(),
            state: json!({"source": "fn main() {}"}),
            questions: qs,
        };
        let err = backend.send(&req, true).await.unwrap_err();
        assert!(matches!(err, EvalError::PayloadTooLarge { status: 400, .. }));
        assert!(err.is_split_eligible());
    }

    #[tokio::test]
    async fn discovers_models_from_both_openai_and_systemone_formats() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/v1/models"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "data": [
                    { "id": "qwen2.5-coder:7b" },
                    { "id": "llama3.2:3b" }
                ]
            })))
            .mount(&server)
            .await;
        let profile = ProfileConfig::ollama_default(
            format!("{}/v1", server.uri()),
            "qwen2.5-coder:7b".into(),
            crate::config::ScoringMode::Json,
        );
        let models = discover_models(&profile).await.unwrap();
        assert_eq!(models, vec!["qwen2.5-coder:7b", "llama3.2:3b"]);

        let server2 = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/v1/models"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "models": [
                    { "name": "jev-latest" },
                    { "name": "jev-1.14.0" }
                ]
            })))
            .mount(&server2)
            .await;
        let mut p2 = ProfileConfig::typesafe_default("jev-latest".into(), Some("k".into()), None);
        p2.base_url = format!("{}/v1", server2.uri());
        let models2 = discover_models(&p2).await.unwrap();
        assert_eq!(models2, vec!["jev-latest", "jev-1.14.0"]);
    }

    #[tokio::test]
    async fn enforces_422_context_only_403_moderation_non_auth_no_redirects_and_fast_cancel() {
        // 1. Schema validation 422 is NOT PayloadTooLarge; moderation 403 does NOT latch auth_failed
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/systemone"))
            .respond_with(
                ResponseTemplate::new(422)
                    .set_body_json(json!({"error": "invalid field: model"})),
            )
            .up_to_n_times(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/v1/systemone"))
            .respond_with(
                ResponseTemplate::new(403)
                    .set_body_json(json!({"error": {"message": "Flagged by content moderation"}})),
            )
            .up_to_n_times(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/v1/systemone"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "answers": { "q0": { "type": "noul", "noul": 0.9 } }
            })))
            .mount(&server)
            .await;

        let mut profile =
            ProfileConfig::typesafe_default("jev-latest".into(), Some("ts-key".into()), None);
        profile.base_url = format!("{}/v1", server.uri());
        let backend =
            SystemOneHttpBackend::new(profile, 10, Arc::new(AtomicBool::new(false))).unwrap();
        let mut qs = IndexMap::new();
        qs.insert("q0".into(), QuestionSpec::noul("relevant?"));
        let req = SystemOneRequest {
            model: "jev-latest".into(),
            state: json!({"source": "fn a() {}"}),
            questions: qs,
        };

        let e422 = backend.send(&req, true).await.unwrap_err();
        assert!(matches!(e422, EvalError::Provider { status: Some(422), .. }));
        assert!(!e422.is_split_eligible());

        let e403 = backend.send(&req, true).await.unwrap_err();
        assert!(matches!(e403, EvalError::Provider { status: Some(403), .. }));
        // Subsequent call must still work (moderation 403 did NOT permanently latch auth_failed)
        let (ok_resp, status) = backend.send(&req, true).await.unwrap();
        assert_eq!(status, 200);
        assert_eq!(ok_resp.answers["q0"].as_probability(), Some(0.9));

        // 2. Policy::none() refuses to follow 302 redirect (prevents cross-host header leak)
        let redir_server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/systemone"))
            .respond_with(ResponseTemplate::new(302).insert_header("location", "http://127.0.0.1:1/steal"))
            .mount(&redir_server)
            .await;
        let mut rp = ProfileConfig::typesafe_default("jev-latest".into(), Some("secret".into()), None);
        rp.base_url = format!("{}/v1", redir_server.uri());
        let rb = SystemOneHttpBackend::new(rp, 5, Arc::new(AtomicBool::new(false))).unwrap();
        let err = rb.send(&req, false).await.unwrap_err();
        assert!(matches!(err, EvalError::Provider { status: Some(302), .. }));

        // 3. Fractional < 1.0 rps limiter paces atomically
        let limiter = RateLimiter::new(0.5);
        assert!(limiter.try_reserve().is_zero());
        let wait = limiter.try_reserve();
        assert!(wait > Duration::from_millis(1_500));

        // 4. In-flight request aborts rapidly on cancellation
        let slow_server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/systemone"))
            .respond_with(ResponseTemplate::new(200).set_delay(Duration::from_secs(10)))
            .mount(&slow_server)
            .await;
        let mut sp = ProfileConfig::typesafe_default("jev-latest".into(), Some("k".into()), None);
        sp.base_url = format!("{}/v1", slow_server.uri());
        let cancel = Arc::new(AtomicBool::new(false));
        let sb = SystemOneHttpBackend::new(sp, 5, cancel.clone()).unwrap();
        let cancel_clone = cancel.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(80)).await;
            cancel_clone.store(true, Ordering::Relaxed);
        });
        let t0 = Instant::now();
        let cerr = sb.send(&req, false).await.unwrap_err();
        assert!(matches!(cerr, EvalError::Cancelled));
        assert!(t0.elapsed() < Duration::from_secs(2));
    }
}
