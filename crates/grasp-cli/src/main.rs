mod auth;
mod skill;

use anyhow::{anyhow, Result};
use clap::{Args, Parser, Subcommand, ValueEnum};
use grasp_core::cache::{CacheOptions, EvaluationCache};
use grasp_core::client::{
    build_http_backend, cache_namespace_for_profile, DecisionBackend, Evaluator, ReplayBackend,
};
use grasp_core::config::{
    cache_dir, config_file_path, load_app_config, resolve_profile, save_app_config, ProfileConfig,
    ProfileOverrides, PromptMode, RetrievalStrategy, ScoringMode,
};
use grasp_core::file_types::{parse_file_types, FileType};
use grasp_core::fs::{FilesystemPolicy, RepoFilesystem};
use grasp_core::render::{
    render_inventory_text, render_result_grep, render_result_json, render_result_paths,
    render_result_text, DEFAULT_MAX_OUTPUT_BYTES, DEFAULT_MAX_SOURCE_BYTES,
};
use grasp_core::retrieve::{retrieve, SearchOptions};
use grasp_core::trace::{ReplayStore, TraceRecorder};
use grasp_core::types::RetrievalStatus;
use std::io::{IsTerminal, Write};
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

#[derive(Debug, Clone, Copy, ValueEnum)]
enum OutputFormat {
    Text,
    Json,
    Grep,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum StrategyArg {
    Hybrid,
    Hierarchical,
}

impl From<StrategyArg> for RetrievalStrategy {
    fn from(v: StrategyArg) -> Self {
        match v {
            StrategyArg::Hybrid => RetrievalStrategy::Hybrid,
            StrategyArg::Hierarchical => RetrievalStrategy::Hierarchical,
        }
    }
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum PromptModeArg {
    Noul,
    ScoreChoice,
}

impl From<PromptModeArg> for PromptMode {
    fn from(v: PromptModeArg) -> Self {
        match v {
            PromptModeArg::Noul => PromptMode::Noul,
            PromptModeArg::ScoreChoice => PromptMode::ScoreChoice,
        }
    }
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum ScoringModeArg {
    Json,
    Logprobs,
}

impl From<ScoringModeArg> for ScoringMode {
    fn from(v: ScoringModeArg) -> Self {
        match v {
            ScoringModeArg::Json => ScoringMode::Json,
            ScoringModeArg::Logprobs => ScoringMode::Logprobs,
        }
    }
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum ProgressArg {
    /// TTY spinner when interactive; periodic stderr heartbeat every 5s in non-TTY shells
    Auto,
    /// Periodic plain-text progress lines on stderr
    Plain,
    /// Periodic NDJSON progress objects on stderr
    Json,
    /// Disable progress output on stderr
    Off,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum RerankPromptArg {
    /// Binary yes/no relevance probability per passage (fastest)
    Noul,
    /// Multi-grade ordinal relevance score (0..3) per passage
    Ordinal,
    /// Combined binary + ordinal average per passage
    Hybrid,
}

impl From<RerankPromptArg> for grasp_core::rerank::RerankPromptStyle {
    fn from(v: RerankPromptArg) -> Self {
        match v {
            RerankPromptArg::Noul => Self::Noul,
            RerankPromptArg::Ordinal => Self::Ordinal,
            RerankPromptArg::Hybrid => Self::Hybrid,
        }
    }
}

#[derive(Debug, Clone, Args)]
struct PolicyArgs {
    /// Include hidden files and directories
    #[arg(long)]
    hidden: bool,
    /// Ignore .gitignore and .ignore rules
    #[arg(long)]
    no_ignore: bool,
    /// Include dependency/build directories (node_modules, target, dist, etc.)
    #[arg(long)]
    include_dependencies: bool,
    /// Include sensitive filenames, private keys, and high-entropy secret matches
    #[arg(long)]
    include_sensitive: bool,
    /// Only search these comma-separated file categories (code, config, docs, data, audio, video, archives, logs, temp, unknown; repeatable)
    #[arg(long = "only", value_name = "TYPES")]
    only: Vec<String>,
    /// Exclude these comma-separated file categories (code, config, docs, data, audio, video, archives, logs, temp, unknown; wins over --only)
    #[arg(long = "exclude-types", value_name = "TYPES")]
    exclude_types: Vec<String>,
    /// Skip paths matching a root-relative gitignore pattern (repeatable)
    #[arg(long = "exclude", value_name = "PATTERN")]
    exclude: Vec<String>,
    /// Include or exclude files matching a glob pattern, like ripgrep `-g` (repeatable; prefix `!` to exclude, e.g. `-g '*.ts' -g '!*.test.*'`)
    #[arg(short = 'g', long = "glob", value_name = "GLOB")]
    globs: Vec<String>,
}

impl PolicyArgs {
    fn into_policy(self) -> Result<FilesystemPolicy> {
        let only = parse_file_types(&self.only)?;
        let exclude_types = parse_file_types(&self.exclude_types)?;
        for pat in &self.exclude {
            if pat.trim().is_empty()
                || pat.starts_with('!')
                || pat.starts_with('#')
                || pat.contains('\n')
                || pat.contains('\r')
            {
                anyhow::bail!(
                    "--exclude takes a gitignore pattern without a leading ! or # or newlines"
                );
            }
        }
        let mut exclude = self.exclude;
        exclude.sort();
        exclude.dedup();
        Ok(FilesystemPolicy {
            only,
            exclude_types,
            hidden: self.hidden,
            no_ignore: self.no_ignore,
            include_dependencies: self.include_dependencies,
            include_sensitive: self.include_sensitive,
            exclude,
            globs: self.globs,
        })
    }
}

#[derive(Debug, Parser)]
#[command(
    name = "grasp",
    version,
    about = "Semantic code retrieval powered by a System 1 or OpenAI-compatible decision model",
    after_help = "Exit codes:\n  0    Complete search\n  1    Fatal CLI, config, auth, invalid-root, or offline-endpoint error\n  2    Incomplete search returning partial results (--timeout, --max-requests, or operational issues)\n  130  Interrupted (SIGINT)",
    subcommand_negates_reqs = true,
    args_conflicts_with_subcommands = true
)]
struct Cli {
    #[command(subcommand)]
    command: Option<Commands>,

    /// Natural-language behavioral question to search for
    query: Option<String>,

    /// Root directory to search (defaults to current working directory)
    root: Option<PathBuf>,

    /// Named profile from ~/.config/grasp/config.toml
    #[arg(long)]
    profile: Option<String>,

    /// Optional dotenv file to load credentials from
    #[arg(long)]
    env_file: Option<PathBuf>,

    /// Output format
    #[arg(long, value_enum, default_value_t = OutputFormat::Text)]
    format: OutputFormat,

    /// Record exact requests/responses (without credentials) to DIR/trace.jsonl
    #[arg(long, value_name = "DIR", help_heading = "Advanced / Tuning")]
    trace: Option<PathBuf>,

    /// Replay responses offline from DIR/trace.jsonl (zero network calls)
    #[arg(long, value_name = "DIR", help_heading = "Advanced / Tuning")]
    replay: Option<PathBuf>,

    /// Discovery strategy (hybrid BM25+symbol+import seeding vs pure hierarchical BFS)
    #[arg(long, value_enum, help_heading = "Advanced / Tuning")]
    strategy: Option<StrategyArg>,

    /// Decision prompt primitive mode (boolean noul vs calibrated ordinal score + choice)
    #[arg(long, value_enum, help_heading = "Advanced / Tuning")]
    prompt_mode: Option<PromptModeArg>,

    /// Override OpenAI-compatible scoring mode (batched json vs token logprobs)
    #[arg(long, value_enum, help_heading = "Advanced / Tuning")]
    scoring_mode: Option<ScoringModeArg>,

    /// Disable disk cache reads and writes
    #[arg(long, global = true)]
    no_cache: bool,

    /// Override maximum concurrent provider requests
    #[arg(long, help_heading = "Advanced / Tuning")]
    concurrency: Option<usize>,

    /// Maximum provider requests before bounding search
    #[arg(long, default_value_t = 1_000, help_heading = "Advanced / Tuning")]
    max_requests: usize,

    /// Cap verbatim source bytes for text output (0 = unlimited)
    #[arg(long, default_value_t = DEFAULT_MAX_SOURCE_BYTES)]
    max_source_bytes: usize,

    /// Cap total stdout bytes for text output (0 = unlimited)
    #[arg(long, default_value_t = DEFAULT_MAX_OUTPUT_BYTES)]
    max_output_bytes: usize,

    /// Wall-clock timeout in seconds (returns partial results if reached; 0 = unlimited)
    #[arg(long, value_name = "SECS", default_value_t = 0)]
    timeout: u64,

    /// Stderr progress mode (auto emits a periodic heartbeat in non-TTY agent shells)
    #[arg(long, global = true, value_enum, default_value_t = ProgressArg::Auto)]
    progress: ProgressArg,

    /// Omit trailing declaration locations section
    #[arg(long)]
    no_locations: bool,

    /// Run a 100%-exhaustive AST/comment-filtered caller sweep for SYMBOL and attach it to results (repeatable)
    #[arg(long = "callers", value_name = "SYMBOL")]
    callers: Vec<String>,

    /// Automatically attach 100%-exhaustive caller sweeps for the primary symbols discovered in top results
    #[arg(long)]
    exhaustive: bool,

    /// Print ranked file paths only (one path per line)
    #[arg(long)]
    paths: bool,

    /// Cap number of returned files (0 = default)
    #[arg(long, value_name = "N")]
    max_files: Option<usize>,

    /// Low-latency semantic mode (12 seeds, single wave, top-2 deep selection)
    #[arg(long)]
    fast: bool,

    /// Run local lexical recall only without calling any decision model (emits score: null)
    #[arg(long)]
    local_only: bool,

    #[command(flatten)]
    policy: PolicyArgs,
}

#[derive(Debug, Clone, Args)]
struct AuthCommandArgs {
    #[arg(long)]
    profile: Option<String>,
    /// Provider preset ID (typesafe, openrouter, ollama, llama-cpp, vllm, local-systemone, openai, systemone-custom, openai-custom, or custom from providers.toml)
    #[arg(long)]
    preset: Option<String>,
    /// Wire protocol (systemone | openai-chat)
    #[arg(long)]
    protocol: Option<String>,
    /// Scoring mode for openai-chat endpoints (json | logprobs)
    #[arg(long)]
    scoring_mode: Option<String>,
    #[arg(long)]
    base_url: Option<String>,
    /// Custom relative path template for decision requests (supports {model})
    #[arg(long)]
    decision_path: Option<String>,
    /// Custom relative path for health checks
    #[arg(long)]
    health_path: Option<String>,
    /// Optional relative path for token identity lookup
    #[arg(long)]
    whoami_path: Option<String>,
    #[arg(long)]
    model: Option<String>,
    /// Auth kind (bearer | basic | header | none)
    #[arg(long = "auth")]
    auth_kind: Option<String>,
    /// Header name when --auth header (defaults to x-api-key)
    #[arg(long)]
    header_name: Option<String>,
    /// Store an env-var reference instead of an inline token (e.g. OPENROUTER_API_KEY)
    #[arg(long)]
    token_env: Option<String>,
    #[arg(long)]
    username: Option<String>,
    /// Extra HTTP header in Name=Value form (repeatable)
    #[arg(long = "header", value_name = "NAME=VALUE")]
    headers: Vec<String>,
    /// Set OpenRouter provider.require_parameters=true
    #[arg(long)]
    require_parameters: bool,
    #[arg(long)]
    max_state_tokens: Option<usize>,
    #[arg(long)]
    concurrency: Option<usize>,
    #[arg(long)]
    timeout_ms: Option<u64>,
    /// Configure non-interactively (reads bearer token / password from stdin when needed)
    #[arg(long)]
    stdin: bool,
    /// Set this profile as the default even when other profiles already exist
    #[arg(long)]
    set_default: bool,
    /// Skip live connection check
    #[arg(long)]
    no_verify: bool,
}

#[derive(Debug, Subcommand)]
enum Commands {
    /// Configure credentials and model backend interactively or non-interactively (--stdin)
    Auth(Box<AuthCommandArgs>),
    /// List, switch, or remove saved model profiles
    Profiles {
        #[command(subcommand)]
        action: Option<ProfileAction>,
    },
    /// Verify connectivity and model response with a synthetic decision
    Doctor {
        #[arg(long)]
        profile: Option<String>,
        #[arg(long)]
        env_file: Option<PathBuf>,
        /// Show the full endpoint host unmasked
        #[arg(long)]
        show_host: bool,
    },
    /// Preview eligible files and bytes without making any model calls
    Files {
        root: Option<PathBuf>,
        /// List every eligible relative path
        #[arg(long)]
        list: bool,
        /// Emit JSON inventory
        #[arg(long, value_enum, default_value_t = OutputFormat::Text)]
        format: OutputFormat,
        #[command(flatten)]
        policy: PolicyArgs,
    },
    /// Manage local evaluation cache
    Cache {
        #[command(subcommand)]
        action: CacheAction,
    },
    /// Find code definitions, imports, and call sites (recall + decision-model precision, or --local-only for syntactic recall)
    Callers {
        /// Symbol identifier(s) to trace, comma-separated (e.g. `validateToken` or `parseHeader,parseBody`)
        symbol: String,
        /// Target repository directory (defaults to current working directory)
        root: Option<PathBuf>,
        /// Maximum call sites to print per symbol (0 = unlimited)
        #[arg(long, default_value_t = 0)]
        max_sites: usize,
        /// Also include comment-only mentions in output
        #[arg(long)]
        comments: bool,
        /// Run deterministic local recall only (0 model calls; sites marked `judged: false`)
        #[arg(long)]
        local_only: bool,
        /// Decision-model acceptance threshold when judging sites (default 0.50)
        #[arg(long)]
        threshold: Option<f64>,
        /// Optional specific target definition anchor `path:line` to disambiguate overloaded symbols
        #[arg(long, value_name = "PATH:LINE")]
        target: Option<String>,
        #[arg(long)]
        profile: Option<String>,
        #[arg(long)]
        env_file: Option<PathBuf>,
        #[arg(long, value_name = "DIR")]
        trace: Option<PathBuf>,
        #[arg(long, value_name = "DIR")]
        replay: Option<PathBuf>,
        #[arg(long, value_enum, default_value_t = OutputFormat::Text)]
        format: OutputFormat,
        #[command(flatten)]
        policy: PolicyArgs,
    },
    /// Show full definition body, AST-filtered + model-judged call sites, string bindings, tests, and AGENTS.md (use --local-only for 0 model calls)
    #[command(visible_alias = "def")]
    Impact {
        /// Symbol identifier(s) to inspect, comma-separated (e.g. `validateToken` or `parse_header,parse_body`)
        symbol: String,
        /// Target repository directory (defaults to current working directory)
        root: Option<PathBuf>,
        /// Maximum call sites to print per symbol (0 = unlimited)
        #[arg(long, default_value_t = 0)]
        max_sites: usize,
        /// Call-graph depth (1 = direct sites, 2 = enclosing wrappers, 3 = wrappers of wrappers)
        #[arg(long, default_value_t = 1)]
        depth: usize,
        /// Maximum lines to show per definition body (0 = unlimited; default 200)
        #[arg(long, default_value_t = 200)]
        max_def_lines: usize,
        /// Optional accompanying regex pattern to also sweep across text/template/JSON/config files (e.g. `--grep 'x-request-id'`)
        #[arg(long = "grep", value_name = "PATTERN")]
        grep_pat: Option<String>,
        /// Also include documentation files (`*.md`, `*.rst`) in `--grep` sweeps
        #[arg(long)]
        docs: bool,
        /// Cap matches printed by `--grep` (0 = unlimited, default 0)
        #[arg(long, default_value_t = 0)]
        max_matches: usize,
        /// Show all comment-only mentions (even when > 5)
        #[arg(long)]
        comments: bool,
        /// Run deterministic local recall only (0 model calls; sites marked `judged: false`)
        #[arg(long)]
        local_only: bool,
        /// Decision-model acceptance threshold when judging sites (default 0.50)
        #[arg(long)]
        threshold: Option<f64>,
        /// Optional specific target definition anchor `path:line` to disambiguate overloaded symbols
        #[arg(long, value_name = "PATH:LINE")]
        target: Option<String>,
        #[arg(long)]
        profile: Option<String>,
        #[arg(long)]
        env_file: Option<PathBuf>,
        #[arg(long, value_name = "DIR")]
        trace: Option<PathBuf>,
        #[arg(long, value_name = "DIR")]
        replay: Option<PathBuf>,
        #[arg(long, value_enum, default_value_t = OutputFormat::Text)]
        format: OutputFormat,
        #[command(flatten)]
        policy: PolicyArgs,
    },
    /// Rerank JSONL candidate passages from stdin or --input using the decision model (or --local-only BM25 ablation)
    Rerank {
        /// Query string (optional if every JSONL line includes `"query"`)
        #[arg(short = 'q', long)]
        query: Option<String>,
        /// Optional JSONL file path (reads stdin when omitted)
        #[arg(short = 'i', long, value_name = "PATH")]
        input: Option<PathBuf>,
        /// Cap returned ranked passages (0 = return all)
        #[arg(long, default_value_t = 0)]
        top_k: usize,
        /// Maximum characters kept per passage in each model batch
        #[arg(long, default_value_t = grasp_core::rerank::DEFAULT_MAX_PASSAGE_CHARS)]
        max_passage_chars: usize,
        /// Maximum candidate passages packed into a single model request
        #[arg(long, default_value_t = grasp_core::rerank::DEFAULT_MAX_BATCH_ITEMS)]
        batch_items: usize,
        /// Document reranking prompt strategy
        #[arg(long, value_enum, default_value_t = RerankPromptArg::Noul)]
        prompt_style: RerankPromptArg,
        /// Rank locally via BM25 only without calling any decision model (emits score: null)
        #[arg(long)]
        local_only: bool,
        #[arg(long)]
        profile: Option<String>,
        #[arg(long)]
        env_file: Option<PathBuf>,
        #[arg(long, value_name = "DIR")]
        trace: Option<PathBuf>,
        #[arg(long, value_name = "DIR")]
        replay: Option<PathBuf>,
        #[arg(long, value_enum, default_value_t = OutputFormat::Text)]
        format: OutputFormat,
    },
    /// Instant AST-enriched regex search with enclosing symbols, code/string/comment tags, package counts, and AGENTS.md (0 model calls)
    Grep {
        /// Regular expression pattern to search for
        pattern: String,
        /// Target repository directory (defaults to current working directory)
        root: Option<PathBuf>,
        /// Only return matches in executable code and interpolated template literals (skip plain strings and comments)
        #[arg(long)]
        code_only: bool,
        /// Also search documentation files (`*.md`, `*.rst`, etc.)
        #[arg(long)]
        docs: bool,
        /// Maximum matches to print (0 = unlimited)
        #[arg(long, default_value_t = 200)]
        max_matches: usize,
        #[arg(long, value_enum, default_value_t = OutputFormat::Text)]
        format: OutputFormat,
        #[command(flatten)]
        policy: PolicyArgs,
    },
    /// Install the embedded grasp agent skill (Devin, Claude Code, Codex)
    Skill {
        /// Target agent(s) to install for (devin, claude, codex; repeatable)
        #[arg(long = "agent", value_name = "NAME")]
        agents: Vec<String>,
        /// Install user-wide instead of into the current project
        #[arg(long)]
        global: bool,
        /// Skip interactive prompts (installs for all supported agents if --agent omitted)
        #[arg(long)]
        yes: bool,
        /// Print the embedded SKILL.md to stdout without writing files
        #[arg(long = "print")]
        print_only: bool,
        /// Target project directory (defaults to current working directory)
        root: Option<PathBuf>,
    },
}

#[derive(Debug, Subcommand)]
enum ProfileAction {
    /// List saved profiles
    List {
        /// Show full endpoint hosts unmasked
        #[arg(long)]
        show_host: bool,
    },
    /// Set the default profile
    Use { name: String },
    /// Remove a saved profile
    Remove { name: String },
}

#[derive(Debug, Subcommand)]
enum CacheAction {
    /// Clear all cached model answers
    Clear,
    /// Show cache directory, entry count, size on disk, and TTL
    Stats,
    /// Print the cache directory path
    Path,
}

fn parse_target_anchor(raw: &str) -> Option<(String, usize)> {
    let (path, line_s) = raw.rsplit_once(':')?;
    let line = line_s.trim().parse::<usize>().ok()?;
    (!path.trim().is_empty() && line > 0).then(|| (path.trim().to_string(), line))
}

fn build_subcommand_evaluator(
    profile: Option<String>,
    env_file: Option<PathBuf>,
    trace: Option<PathBuf>,
    replay: Option<PathBuf>,
    no_cache: bool,
    policy_version: String,
    cancelled: Arc<AtomicBool>,
) -> Result<Arc<Evaluator>> {
    let overrides = ProfileOverrides {
        profile,
        env_file,
        ..Default::default()
    };
    let (profile_name, profile_cfg) = if replay.is_some() {
        resolve_profile(&overrides).unwrap_or_else(|_| ("replay".to_string(), ProfileConfig::default()))
    } else {
        resolve_profile(&overrides).map_err(|e| {
            anyhow!("{e}\nHint: pass `--local-only` for 0-model-call unjudged syntactic recall.")
        })?
    };
    let cache = if no_cache || replay.is_some() {
        None
    } else {
        Some(Arc::new(EvaluationCache::new(CacheOptions::new(
            cache_dir(),
            true,
        ))))
    };
    let backend: Arc<dyn DecisionBackend> = if let Some(replay_dir) = replay {
        let store = ReplayStore::load(&replay_dir)?;
        let ns = cache_namespace_for_profile(&profile_cfg, policy_version.clone());
        Arc::new(ReplayBackend::new(store, ns))
    } else {
        build_http_backend(profile_cfg.clone(), 1_000, cancelled)?
    };
    let trace_rec = match trace {
        Some(dir) => Some(Arc::new(TraceRecorder::open(&dir)?)),
        None => None,
    };
    Ok(Arc::new(
        Evaluator::new(
            profile_name,
            profile_cfg,
            policy_version,
            backend,
            cache,
            trace_rec,
        )
        .with_max_requests(1_000),
    ))
}

fn write_stdout_clean(text: &str) -> Result<()> {
    if let Err(err) = std::io::stdout().write_all(text.as_bytes()) {
        if err.kind() == std::io::ErrorKind::BrokenPipe {
            return Ok(());
        }
        return Err(err.into());
    }
    Ok(())
}

#[tokio::main]
async fn main() -> ExitCode {
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .with_writer(std::io::stderr)
        .init();

    let cancelled = Arc::new(AtomicBool::new(false));
    {
        let flag = cancelled.clone();
        tokio::spawn(async move {
            if tokio::signal::ctrl_c().await.is_ok() {
                flag.store(true, Ordering::Relaxed);
            }
        });
    }

    let cli = Cli::parse();
    match run(cli, cancelled.clone()).await {
        Ok(code) => code,
        Err(err) => {
            if cancelled.load(Ordering::Relaxed) {
                let _ = writeln!(std::io::stderr(), "Interrupted.");
                return ExitCode::from(130);
            }
            let _ = writeln!(std::io::stderr(), "Error: {err:#}");
            ExitCode::from(1)
        }
    }
}

async fn run(cli: Cli, cancelled: Arc<AtomicBool>) -> Result<ExitCode> {
    if let Some(cmd) = cli.command {
        return match cmd {
            Commands::Auth(a) => {
                let a = *a;
                auth::run_auth(
                    auth::AuthCliArgs {
                        profile: a.profile,
                        preset: a.preset,
                        protocol: a.protocol,
                        scoring_mode: a.scoring_mode,
                        base_url: a.base_url,
                        decision_path: a.decision_path,
                        health_path: a.health_path,
                        whoami_path: a.whoami_path,
                        model: a.model,
                        auth_kind: a.auth_kind,
                        header_name: a.header_name,
                        token_env: a.token_env,
                        username: a.username,
                        headers: a.headers,
                        require_parameters: a.require_parameters,
                        max_state_tokens: a.max_state_tokens,
                        concurrency: a.concurrency,
                        timeout_ms: a.timeout_ms,
                        stdin: a.stdin,
                        set_default: a.set_default,
                        no_verify: a.no_verify,
                    },
                    cancelled,
                )
                .await?;
                Ok(ExitCode::SUCCESS)
            }
            Commands::Profiles { action } => {
                run_profiles(action.unwrap_or(ProfileAction::List { show_host: false }))?;
                Ok(ExitCode::SUCCESS)
            }
            Commands::Doctor {
                profile,
                env_file,
                show_host,
            } => {
                let (name, prof) = resolve_profile(&ProfileOverrides {
                    profile,
                    env_file,
                    ..Default::default()
                })?;
                let detail = auth::verify_profile(&name, &prof, cancelled, show_host).await?;
                println!("grasp doctor OK [{name}]: {detail}");
                Ok(ExitCode::SUCCESS)
            }
            Commands::Files {
                root,
                list,
                format,
                policy,
            } => {
                let root = root.unwrap_or_else(|| PathBuf::from("."));
                let fs_policy = policy.into_policy()?;
                let repo = RepoFilesystem::new(&root, fs_policy, cancelled.clone())
                    .map_err(|e| anyhow!("cannot open root `{}`: {e}", root.display()))?;
                let inv = repo.inventory(list, |_| {});
                let out = match format {
                    OutputFormat::Json => format!("{}\n", serde_json::to_string_pretty(&inv)?),
                    OutputFormat::Text | OutputFormat::Grep => render_inventory_text(&inv, 20),
                };
                write_stdout_clean(&out)?;
                Ok(exit_code_for_status(inv.status, !inv.issues.is_empty()))
            }
            Commands::Cache { action } => match action {
                CacheAction::Clear => {
                    let cache = EvaluationCache::new(CacheOptions::new(cache_dir(), true));
                    cache.clear()?;
                    println!("Cache cleared.");
                    Ok(ExitCode::SUCCESS)
                }
                CacheAction::Path => {
                    println!("{}", cache_dir().display());
                    Ok(ExitCode::SUCCESS)
                }
                CacheAction::Stats => {
                    let dir = cache_dir();
                    let entries_dir = dir.join("entries");
                    let mut count = 0usize;
                    let mut total_bytes = 0u64;
                    if let Ok(rd) = std::fs::read_dir(&entries_dir) {
                        for entry in rd.flatten() {
                            if let Ok(meta) = entry.metadata()
                                && meta.is_file()
                            {
                                count += 1;
                                total_bytes = total_bytes.saturating_add(meta.len());
                            }
                        }
                    }
                    let opts = CacheOptions::new(dir.clone(), true);
                    println!("Cache path: {}", dir.display());
                    println!(
                        "Entries: {count} ({:.1} KiB on disk; answer-only, no source code stored)",
                        total_bytes as f64 / 1024.0
                    );
                    println!(
                        "Limits: TTL={}h, max_bytes={:.1} MiB",
                        opts.ttl_ms / 3_600_000,
                        opts.max_bytes as f64 / (1024.0 * 1024.0)
                    );
                    Ok(ExitCode::SUCCESS)
                }
            },
            Commands::Callers {
                symbol,
                root,
                max_sites,
                comments,
                local_only,
                threshold,
                target,
                profile,
                env_file,
                trace,
                replay,
                format,
                policy,
            } => {
                let target_parsed: Option<(String, usize)> = target.as_deref().and_then(parse_target_anchor);
                let root = root.unwrap_or_else(|| PathBuf::from("."));
                let fs_policy = policy.into_policy()?;
                let policy_version = fs_policy.fingerprint();
                let repo = RepoFilesystem::new(&root, fs_policy, cancelled.clone())
                    .map_err(|e| anyhow!("cannot open root `{}`: {e}", root.display()))?;
                let syms: Vec<&str> = symbol
                    .split(',')
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .collect();
                let inv = repo.inventory(true, |_| {});
                let all_paths = inv.paths.unwrap_or_default();
                let total_paths = all_paths.len();
                let code_paths: Vec<String> = all_paths
                    .into_iter()
                    .filter(|p| grasp_core::callers::is_code_scannable(p))
                    .collect();
                let mut sweeps = grasp_core::callers::find_multi_callers_in_paths(
                    &repo,
                    &code_paths,
                    total_paths,
                    &syms,
                    max_sites,
                );
                if !local_only {
                    let evaluator = build_subcommand_evaluator(
                        profile,
                        env_file,
                        trace,
                        replay,
                        cli.no_cache,
                        policy_version,
                        cancelled.clone(),
                    )?;
                    for sw in &mut sweeps {
                        let def_prev: String = if let Some((tp, tl)) = &target_parsed {
                            sw.definitions.retain(|d| d.path == *tp && d.line == *tl);
                            grasp_core::judge::read_target_definition_anchor(&repo, tp, *tl)
                        } else {
                            sw.definitions
                                .iter()
                                .take(2)
                                .map(|d| format!("{}:{}: {}", d.path, d.line, d.snippet))
                                .collect::<Vec<_>>()
                                .join("\n")
                        };
                        let _ = grasp_core::judge::judge_caller_sweep(
                            &repo,
                            sw,
                            &def_prev,
                            evaluator.clone(),
                            threshold,
                        )
                        .await
                        .map_err(|e| anyhow!("{e}"))?;
                    }
                }
                let all_empty = sweeps
                    .iter()
                    .all(|sw| sw.total_sites == 0 && sw.string_sites.is_empty());
                let out = match format {
                    OutputFormat::Json => {
                        if sweeps.len() == 1 {
                            format!("{}\n", serde_json::to_string_pretty(&sweeps[0])?)
                        } else {
                            format!("{}\n", serde_json::to_string_pretty(&sweeps)?)
                        }
                    }
                    OutputFormat::Grep => {
                        let mut buf = String::new();
                        for sw in &sweeps {
                            buf.push_str(&grasp_core::callers::render_caller_sweep_grep(sw));
                            if comments {
                                for c in &sw.comment_sites {
                                    buf.push_str(&format!(
                                        "{}:{}: (comment): {}\n",
                                        c.path, c.line, c.snippet
                                    ));
                                }
                            }
                            if sw.total_sites == 0 && sw.string_sites.is_empty() {
                                let sugg = grasp_core::callers::suggest_similar_symbols(
                                    &repo,
                                    &code_paths,
                                    &sw.symbol,
                                    sw,
                                );
                                if !sugg.is_empty() {
                                    let _ = writeln!(
                                        std::io::stderr(),
                                        "grasp: 0 matches for `{}`. Did you mean: {}?",
                                        sw.symbol,
                                        sugg.join(", ")
                                    );
                                }
                            }
                        }
                        buf
                    }
                    OutputFormat::Text => {
                        let mut buf = String::new();
                        for (i, sw) in sweeps.iter_mut().enumerate() {
                            if i > 0 {
                                buf.push('\n');
                            }
                            buf.push_str(&grasp_core::callers::render_caller_sweep_text(sw));
                            if comments && !sw.comment_sites.is_empty() {
                                buf.push_str(&format!(
                                    "Comment mentions ({}):\n",
                                    sw.comment_sites.len()
                                ));
                                for c in &sw.comment_sites {
                                    buf.push_str(&format!(
                                        "  {}:{} (comment): {}\n",
                                        c.path, c.line, c.snippet
                                    ));
                                }
                            }
                            if sw.total_sites == 0 && sw.string_sites.is_empty() {
                                let sugg = grasp_core::callers::suggest_similar_symbols(
                                    &repo,
                                    &code_paths,
                                    &sw.symbol,
                                    sw,
                                );
                                if !sugg.is_empty() {
                                    buf.push_str(&format!(
                                        "Did you mean: {}?\n",
                                        sugg.join(", ")
                                    ));
                                }
                            }
                        }
                        buf
                    }
                };
                write_stdout_clean(&out)?;
                Ok(if all_empty {
                    ExitCode::from(2)
                } else {
                    ExitCode::SUCCESS
                })
            }
            Commands::Impact {
                symbol,
                root,
                max_sites,
                depth,
                max_def_lines,
                grep_pat,
                docs,
                max_matches,
                comments,
                local_only,
                threshold,
                target,
                profile,
                env_file,
                trace,
                replay,
                format,
                policy,
            } => {
                let target_parsed: Option<(String, usize)> = target.as_deref().and_then(parse_target_anchor);
                let root = root.unwrap_or_else(|| PathBuf::from("."));
                let fs_policy = policy.into_policy()?;
                let policy_version = fs_policy.fingerprint();
                let repo = RepoFilesystem::new(&root, fs_policy, cancelled.clone())
                    .map_err(|e| anyhow!("cannot open root `{}`: {e}", root.display()))?;
                let syms: Vec<&str> = symbol
                    .split(',')
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .collect();
                let mut impacts = grasp_core::callers::find_multi_symbol_impact(
                    &repo,
                    &syms,
                    max_sites,
                    depth,
                    max_def_lines,
                );
                if !local_only {
                    let evaluator = build_subcommand_evaluator(
                        profile,
                        env_file,
                        trace,
                        replay,
                        cli.no_cache,
                        policy_version,
                        cancelled.clone(),
                    )?;
                    for imp in &mut impacts {
                        let anchor = target_parsed.as_ref().map(|(p, l)| (p.as_str(), *l));
                        let _ = grasp_core::judge::judge_symbol_impact(
                            &repo,
                            imp,
                            evaluator.clone(),
                            threshold,
                            anchor,
                        )
                        .await
                        .map_err(|e| anyhow!("{e}"))?;
                    }
                }
                let extra_grep = match grep_pat {
                    Some(pat) => Some(
                        grasp_core::callers::grep_pattern(&repo, &pat, false, docs, max_matches)
                            .map_err(|e| anyhow!("invalid --grep pattern `{pat}`: {e}"))?,
                    ),
                    None => None,
                };
                let all_empty = impacts.iter().all(|im| {
                    im.definitions.is_empty()
                        && im.sweep.total_sites == 0
                        && im.sweep.string_sites.is_empty()
                }) && extra_grep.as_ref().is_none_or(|g| g.total_matches == 0);
                let out = match format {
                    OutputFormat::Json => {
                        if impacts.len() == 1 && extra_grep.is_none() {
                            format!("{}\n", serde_json::to_string_pretty(&impacts[0])?)
                        } else {
                            format!(
                                "{}\n",
                                serde_json::to_string_pretty(&serde_json::json!({
                                    "impacts": impacts,
                                    "grep": extra_grep,
                                }))?
                            )
                        }
                    }
                    OutputFormat::Grep => {
                        let mut buf = String::new();
                        for imp in &impacts {
                            buf.push_str(&grasp_core::callers::render_caller_sweep_grep(&imp.sweep));
                            if imp.definitions.is_empty()
                                && imp.sweep.total_sites == 0
                                && imp.sweep.string_sites.is_empty()
                                && !imp.did_you_mean.is_empty()
                            {
                                let _ = writeln!(
                                    std::io::stderr(),
                                    "grasp: 0 matches for `{}`. Did you mean: {}?",
                                    imp.symbol,
                                    imp.did_you_mean.join(", ")
                                );
                            }
                        }
                        if let Some(g) = &extra_grep {
                            buf.push_str(&grasp_core::callers::render_grep_result_compact(g));
                        }
                        buf
                    }
                    OutputFormat::Text => {
                        let mut buf =
                            grasp_core::callers::render_multi_symbol_impact_text(&impacts);
                        if comments {
                            for imp in &impacts {
                                if imp.sweep.comment_sites.len() > 5 {
                                    buf.push_str(&format!(
                                        "\nAll comment mentions for `{}` ({} filtered):\n",
                                        imp.symbol, imp.sweep.comment_mentions_filtered
                                    ));
                                    for c in &imp.sweep.comment_sites {
                                        buf.push_str(&format!(
                                            "  {}:{} (comment): {}\n",
                                            c.path, c.line, c.snippet
                                        ));
                                    }
                                }
                            }
                        }
                        if let Some(g) = &extra_grep {
                            buf.push('\n');
                            buf.push_str(&grasp_core::callers::render_grep_result_text(g));
                        }
                        buf
                    }
                };
                write_stdout_clean(&out)?;
                Ok(if all_empty {
                    ExitCode::from(2)
                } else {
                    ExitCode::SUCCESS
                })
            }
            Commands::Rerank {
                query,
                input,
                top_k,
                max_passage_chars,
                batch_items,
                prompt_style,
                local_only,
                profile,
                env_file,
                trace,
                replay,
                format,
            } => {
                let raw_jsonl = match input {
                    Some(path) => std::fs::read_to_string(&path)
                        .map_err(|e| anyhow!("cannot read `{}`: {e}", path.display()))?,
                    None => {
                        let mut buf = String::new();
                        std::io::Read::read_to_string(&mut std::io::stdin(), &mut buf)?;
                        buf
                    }
                };
                let (q, candidates) =
                    grasp_core::rerank::parse_rerank_jsonl(&raw_jsonl, query.as_deref())
                        .map_err(|e| anyhow!("{e}"))?;
                let evaluator = if local_only {
                    None
                } else {
                    Some(build_subcommand_evaluator(
                        profile,
                        env_file,
                        trace,
                        replay,
                        cli.no_cache,
                        "rerank-v1".to_string(),
                        cancelled.clone(),
                    )?)
                };
                let opts = grasp_core::rerank::RerankOptions {
                    domain: grasp_core::calibrate::CalibrationDomain::Docs,
                    top_k,
                    max_passage_chars,
                    max_batch_items: batch_items,
                    prompt_style: prompt_style.into(),
                    ..Default::default()
                };
                let opts = grasp_core::rerank::RerankOptions { local_only, ..opts };
                let res =
                    grasp_core::rerank::rerank_passages(&q, &candidates, evaluator, &opts)
                        .await
                        .map_err(|e| anyhow!("{e}"))?;
                let out = match format {
                    OutputFormat::Json => format!("{}\n", serde_json::to_string_pretty(&res)?),
                    OutputFormat::Text | OutputFormat::Grep => {
                        grasp_core::rerank::render_rerank_text(&res)
                    }
                };
                write_stdout_clean(&out)?;
                Ok(ExitCode::SUCCESS)
            }
            Commands::Grep {
                pattern,
                root,
                code_only,
                docs,
                max_matches,
                format,
                policy,
            } => {
                let root = root.unwrap_or_else(|| PathBuf::from("."));
                let fs_policy = policy.into_policy()?;
                let repo = RepoFilesystem::new(&root, fs_policy, cancelled.clone())
                    .map_err(|e| anyhow!("cannot open root `{}`: {e}", root.display()))?;
                let res = grasp_core::callers::grep_pattern(
                    &repo,
                    &pattern,
                    code_only,
                    docs,
                    max_matches,
                )
                .map_err(|e| anyhow!("invalid regex pattern `{pattern}`: {e}"))?;
                let out = match format {
                    OutputFormat::Json => format!("{}\n", serde_json::to_string_pretty(&res)?),
                    OutputFormat::Grep => grasp_core::callers::render_grep_result_compact(&res),
                    OutputFormat::Text => grasp_core::callers::render_grep_result_text(&res),
                };
                write_stdout_clean(&out)?;
                Ok(ExitCode::SUCCESS)
            }
            Commands::Skill {
                agents,
                global,
                yes,
                print_only,
                root,
            } => {
                skill::run_skill(skill::SkillCliArgs {
                    agents,
                    global,
                    yes,
                    print_only,
                    root,
                })?;
                Ok(ExitCode::SUCCESS)
            }
        };
    }

    let query = cli
        .query
        .filter(|q| !q.trim().is_empty())
        .ok_or_else(|| anyhow!("Provide a search question. Run `grasp --help` for usage."))?;
    let root = cli.root.unwrap_or_else(|| PathBuf::from("."));
    let policy = cli.policy.into_policy()?;
    let policy_version = policy.fingerprint();

    // Pure `--only docs --local-only`: run local heading-chunked BM25 recall without credentials!
    if cli.local_only && policy.only.len() == 1 && policy.only[0] == FileType::Docs {
        let repo = RepoFilesystem::new(&root, policy, cancelled.clone())
            .map_err(|e| anyhow!("cannot open root `{}`: {e}", root.display()))?;
        let res = grasp_core::docs::retrieve_documents(
            &repo,
            &query,
            None,
            cli.fast,
            true,
            cli.max_files.unwrap_or(0),
        )
        .await
        .map_err(|e| anyhow!("{e}"))?;
        let out = match cli.format {
            OutputFormat::Json => format!("{}\n", render_result_json(&res)?),
            OutputFormat::Grep => render_result_grep(&res),
            OutputFormat::Text => render_result_text(
                &res,
                cli.max_source_bytes,
                cli.max_output_bytes,
                !cli.no_locations,
            ),
        };
        write_stdout_clean(&out)?;
        return Ok(ExitCode::SUCCESS);
    }

    let overrides = ProfileOverrides {
        profile: cli.profile,
        concurrency: cli.concurrency,
        strategy: cli.strategy.map(Into::into),
        prompt_mode: cli.prompt_mode.map(Into::into),
        scoring_mode: cli.scoring_mode.map(Into::into),
        env_file: cli.env_file,
        ..Default::default()
    };
    let (profile_name, profile) = if cli.replay.is_some() {
        resolve_profile(&overrides).unwrap_or_else(|_| {
            let mut p = ProfileConfig::default();
            if let Some(s) = overrides.strategy {
                p.strategy = s;
            }
            if let Some(pm) = overrides.prompt_mode {
                p.prompt_mode = pm;
            }
            if let Some(sm) = overrides.scoring_mode {
                p.scoring_mode = sm;
            }
            ("replay".to_string(), p)
        })
    } else {
        resolve_profile(&overrides)?
    };

    let cache = if cli.no_cache || cli.replay.is_some() {
        None
    } else {
        Some(Arc::new(EvaluationCache::new(CacheOptions::new(
            cache_dir(),
            true,
        ))))
    };

    // Guard against --trace X --replay X destroying the trace file before replay loads it.
    if let (Some(trace_dir), Some(replay_dir)) = (&cli.trace, &cli.replay) {
        let trace_file = trace_dir.join("trace.jsonl");
        let replay_file = if replay_dir.is_file() {
            replay_dir.clone()
        } else {
            replay_dir.join("trace.jsonl")
        };
        let same_target = trace_file == replay_file
            || match (
                std::fs::canonicalize(trace_dir),
                std::fs::canonicalize(replay_dir),
            ) {
                (Ok(a), Ok(b)) => a == b || a.join("trace.jsonl") == b,
                _ => false,
            };
        if same_target {
            anyhow::bail!(
                "--trace and --replay cannot target the same file ({})",
                replay_file.display()
            );
        }
    }

    // Load ReplayStore BEFORE opening TraceRecorder so replay data is always read first.
    let backend: Arc<dyn DecisionBackend> = if let Some(replay_dir) = cli.replay {
        let store = ReplayStore::load(&replay_dir)?;
        let ns = cache_namespace_for_profile(&profile, policy_version.clone());
        Arc::new(ReplayBackend::new(store, ns))
    } else {
        build_http_backend(profile.clone(), cli.max_requests.max(1), cancelled.clone())?
    };

    let trace = match cli.trace {
        Some(dir) => Some(Arc::new(TraceRecorder::open(&dir)?)),
        None => None,
    };

    let evaluator = Arc::new(
        Evaluator::new(
            profile_name,
            profile,
            policy_version,
            backend,
            cache,
            trace,
        )
        .with_max_requests(cli.max_requests.max(1)),
    );

    let is_tty = std::io::stdout().is_terminal()
        && std::io::stderr().is_terminal()
        && std::env::var_os("CI").is_none();
    let progress_mode = cli.progress;

    let search_cancelled = cancelled.clone();
    let timed_out = Arc::new(AtomicBool::new(false));
    let timeout_task = if cli.timeout > 0 {
        let flag = search_cancelled.clone();
        let to_flag = timed_out.clone();
        let secs = cli.timeout;
        Some(tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_secs(secs)).await;
            to_flag.store(true, Ordering::Relaxed);
            flag.store(true, Ordering::Relaxed);
        }))
    } else {
        None
    };

    // Emit periodic non-TTY heartbeat on stderr every 5s with live phase so coding agents know
    // both that grasp is alive and which pipeline stage it is currently in.
    let heartbeat_done = Arc::new(AtomicBool::new(false));
    let heartbeat_emitted = Arc::new(AtomicBool::new(false));
    let heartbeat_as_json = matches!(progress_mode, ProgressArg::Json);
    let heartbeat_task = match progress_mode {
        ProgressArg::Off => None,
        ProgressArg::Auto if is_tty => None,
        ProgressArg::Auto | ProgressArg::Plain | ProgressArg::Json => {
            let done = heartbeat_done.clone();
            let emitted = heartbeat_emitted.clone();
            let eval_ref = evaluator.clone();
            let as_json = heartbeat_as_json;
            Some(tokio::spawn(async move {
                let started = std::time::Instant::now();
                let mut tick = tokio::time::interval(std::time::Duration::from_secs(5));
                tick.tick().await; // skip t=0
                loop {
                    tick.tick().await;
                    if done.load(Ordering::Relaxed) {
                        break;
                    }
                    let m = eval_ref.metrics();
                    let phase = eval_ref.phase_label();
                    let secs = started.elapsed().as_secs();
                    emitted.store(true, Ordering::Relaxed);
                    if as_json {
                        let _ = writeln!(
                            std::io::stderr(),
                            "{}",
                            serde_json::json!({
                                "event": "progress",
                                "phase": phase,
                                "elapsed_s": secs,
                                "requests": m.requests,
                                "cache_hits": m.cache_hits,
                                "input_tokens": m.input_tokens,
                            })
                        );
                    } else {
                        let _ = writeln!(
                            std::io::stderr(),
                            "grasp: [{phase}] {secs}s ({} model calls, {} cache hits)",
                            m.requests,
                            m.cache_hits
                        );
                    }
                    let _ = std::io::stderr().flush();
                }
            }))
        }
    };

    let show_tty_progress = matches!(progress_mode, ProgressArg::Auto) && is_tty;
    let mut result = retrieve(
        SearchOptions {
            root,
            query,
            policy,
            callers: cli.callers,
            exhaustive: cli.exhaustive,
            max_files: cli.max_files,
            fast: cli.fast,
        },
        evaluator,
        search_cancelled,
        |snap| {
            if show_tty_progress {
                let _ = write!(
                    std::io::stderr(),
                    "\rgrasp: {} files scanned, {} KiB, {} model calls...",
                    snap.files,
                    snap.bytes / 1024,
                    snap.requests
                );
                let _ = std::io::stderr().flush();
            }
        },
    )
    .await?;

    heartbeat_done.store(true, Ordering::Relaxed);
    if let Some(h) = heartbeat_task {
        h.abort();
    }
    if let Some(t) = timeout_task {
        t.abort();
    }
    let was_timed_out = timed_out.load(Ordering::Relaxed);
    if was_timed_out {
        result.status = RetrievalStatus::Incomplete;
        result.issues.retain(|i| i.kind != "cancelled");
        result.issues.push(grasp_core::types::IssueCount {
            kind: "timeout".to_string(),
            count: 1,
        });
        result.hint = Some("Search reached --timeout; increase --timeout for fuller coverage.".into());
    }
    let should_emit_summary = heartbeat_emitted.load(Ordering::Relaxed)
        || (!is_tty
            && !matches!(progress_mode, ProgressArg::Off)
            && matches!(cli.format, OutputFormat::Text));
    if should_emit_summary {
        let secs = result.counts.wall_ms as f64 / 1000.0;
        let incomplete_reason = if was_timed_out {
            Some("timeout")
        } else if result.status == RetrievalStatus::Incomplete {
            result.issues.first().map(|i| i.kind.as_str()).or(Some("incomplete"))
        } else {
            None
        };
        if heartbeat_as_json {
            let _ = writeln!(
                std::io::stderr(),
                "{}",
                serde_json::json!({
                    "event": if was_timed_out { "timeout" } else if incomplete_reason.is_some() { "incomplete" } else { "done" },
                    "status": result.status,
                    "files": result.files.len(),
                    "elapsed_s": (secs * 10.0).round() / 10.0,
                    "requests": result.counts.requests,
                    "cache_hits": result.counts.cache_hits,
                    "input_tokens": result.counts.input_tokens,
                })
            );
        } else if let Some(reason) = incomplete_reason {
            let _ = writeln!(
                std::io::stderr(),
                "grasp: incomplete ({reason}) after {:.1}s (partial results: {} files, {} model calls).",
                secs,
                result.files.len(),
                result.counts.requests,
            );
        } else {
            let tok_str = if result.counts.input_tokens >= 1_000 {
                format!("{:.1}k", result.counts.input_tokens as f64 / 1000.0)
            } else {
                result.counts.input_tokens.to_string()
            };
            let _ = writeln!(
                std::io::stderr(),
                "grasp: done in {:.1}s ({} files, {} model calls, {} input tokens, {} cache hits).",
                secs,
                result.files.len(),
                result.counts.requests,
                tok_str,
                result.counts.cache_hits
            );
        }
        let _ = std::io::stderr().flush();
    }

    if show_tty_progress {
        let _ = write!(std::io::stderr(), "\r\x1b[2K");
        let _ = std::io::stderr().flush();
    }

    let output_text = if cli.paths {
        if result.files.is_empty() {
            let _ = writeln!(
                std::io::stderr(),
                "grasp: 0 confident matches found (try broader terms or `grasp grep`)."
            );
        }
        render_result_paths(&result)
    } else {
        match cli.format {
            OutputFormat::Json => format!("{}\n", render_result_json(&result)?),
            OutputFormat::Grep => render_result_grep(&result),
            OutputFormat::Text => render_result_text(
                &result,
                cli.max_source_bytes,
                cli.max_output_bytes,
                cli.no_locations,
            ),
        }
    };
    if let Err(err) = std::io::stdout().write_all(output_text.as_bytes()) {
        if err.kind() == std::io::ErrorKind::BrokenPipe {
            return Ok(ExitCode::SUCCESS);
        }
        return Err(err.into());
    }

    let has_incomplete_issue = result
        .issues
        .iter()
        .any(|i| !matches!(i.kind.as_str(), "low_confidence_budget" | "resource_limit"));
    Ok(exit_code_for_status(result.status, has_incomplete_issue))
}

fn run_profiles(action: ProfileAction) -> Result<()> {
    let mut cfg = load_app_config()?;
    match action {
        ProfileAction::List { show_host } => {
            if cfg.profiles.is_empty() {
                println!(
                    "No profiles configured in {}. Run `grasp auth` or set TYPESAFE_API_KEY / OPENROUTER_API_KEY.",
                    config_file_path().display()
                );
                return Ok(());
            }
            for (name, p) in &cfg.profiles {
                let marker = if name == &cfg.default_profile { "*" } else { " " };
                let proto = match p.protocol {
                    grasp_core::config::ProtocolKind::SystemOne => "systemone".to_string(),
                    grasp_core::config::ProtocolKind::OpenAiChat => {
                        format!("openai-chat/{}", p.scoring_mode.as_str())
                    }
                };
                let host = if show_host {
                    p.display_host()
                } else {
                    p.display_host_masked()
                };
                println!(
                    "{marker} {name}  ({proto}, {host}, model={}, auth={})",
                    p.model,
                    p.auth.as_str()
                );
            }
        }
        ProfileAction::Use { name } => {
            if !cfg.profiles.contains_key(&name) {
                anyhow::bail!("unknown profile `{name}`");
            }
            cfg.default_profile = name.clone();
            save_app_config(&cfg)?;
            println!("Default profile set to `{name}`.");
        }
        ProfileAction::Remove { name } => {
            if cfg.profiles.shift_remove(&name).is_none() {
                anyhow::bail!("unknown profile `{name}`");
            }
            if cfg.default_profile == name {
                cfg.default_profile = cfg
                    .profiles
                    .keys()
                    .next()
                    .cloned()
                    .unwrap_or_else(|| "default".to_string());
            }
            save_app_config(&cfg)?;
            println!("Removed profile `{name}`.");
        }
    }
    Ok(())
}

fn exit_code_for_status(status: RetrievalStatus, has_operational_issue: bool) -> ExitCode {
    match status {
        RetrievalStatus::Interrupted => ExitCode::from(130),
        RetrievalStatus::Complete => ExitCode::SUCCESS,
        RetrievalStatus::Incomplete => {
            if has_operational_issue {
                ExitCode::from(2)
            } else {
                ExitCode::SUCCESS
            }
        }
    }
}
