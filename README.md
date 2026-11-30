# grasp

Fast, clean-room Rust CLI (`grasp`) and library (`grasp-core`) for **decision-model retrieval, reranking, and semantic code/document judgment** powered by any **System 1** or **OpenAI-compatible** decision model.

`grasp` pairs a fast local Rust recall pass (parallel directory walks, ripgrep-style `-g`/`--glob`, Tree-sitter declaration parsing across TypeScript/TSX/JavaScript/Rust/Python/Go/Astro/C, heading-aware document chunking, and lexical candidate harvesting) with batched decision-model scoring and judgment so coding agents and developers get verbatim, line-numbered excerpts without synthetic scores or repo-specific heuristics.

## How It Works

<p align="center"><img src="assets/how-it-works.gif" alt="Isometric animation: a 6,593-file repository, a local Rust pass that picks candidates, a decision model that scores them, and six ranked files with excerpts handed to the coding agent" width="100%"></p>

1. **Local Rust recall pass (0 model calls):** walk the repository or document tree, drop ignored and secret-bearing files, harvest lexical/AST code candidates (`grasp impact --local-only`, `grasp callers --local-only`, `grasp grep`) or heading-chunked document passages.
2. **Decision model precision & ranking:** batch candidates into KV-cached requests to a System One or OpenAI-compatible decision model for domain-specific relevance scoring (`grasp "<question>"`, `grasp rerank`) and semantic site judgments (`grasp impact`, `grasp callers`).
3. **Transparent provenance:** every numeric score comes directly from the decision model (calibration scoped strictly per `(protocol, model, domain)`, defaulting to identity). Unjudged local-only or AST-closure attachments are explicitly marked `score: null`.

## Benchmarks (Verified on Sealed Holdouts)

Measured on frozen, zero-leakage holdouts with model-on vs model-off ablations and zero synthetic scores (full tables, baselines, and misses in [BENCHMARKS.md](BENCHMARKS.md), `evals/docs/REPORT.md`, and `evals/code/REPORT.md`):

- **Document reranking (`grasp rerank`, 230 official BEIR holdout queries across TREC-COVID, ArguAna, SciDocs, NFCorpus — identical frozen BM25 top-100 candidates):**
  - Macro `nDCG@10`: **`0.4244`** vs BM25 **`0.3170`** (**`+10.74` pts**, strictly above BM25 on all 4/4 holdout datasets), beating `BAAI/bge-reranker-v2-m3` (`0.4007`, **`+2.37` pts**) and `claude-haiku-4-5` listwise (`0.3868`, **`+3.76` pts**).
  - Latency & cost: **`2.76–2.96 s` wall p50** (`2.41–2.53 s` GPU) per 100 passages at **`$0.0178 / 1k` passages** (`34×` cheaper & `17×` faster than LLM listwise).
  - Calibration: pooled 10-bin ECE **`0.0386`** (`95% CI [0.0354, 0.0420]` across 23,000 judgments; `0.0118` across sparse-qrel holdouts; `0.2201` under `19×` prior shift on dense-qrel TREC-COVID).
- **Code semantic retrieval & calibration (25 unseen queries across `ripgrep`, `gin`, `chi`, `zod`):**
  - **`1.0000`** Must-Find Recall (`25/25`), **`0.9233`** MRR (`22/25` Rank-1), **`0.0388`** 10-bin ECE (`95% CI [0.0343, 0.0452]` over `1,488` judgments), **`0`** synthetic scores.
- **Compiler-verified site judgment (`grasp impact` vs `--local-only`, 41 unseen tasks / 1,491 sites across `ripgrep`, `gin`, `chi`):**
  - **`+28.05 pp` precision lift** (`27.70% → 55.75%`, cutting `69.7%` of false positives) at **`99.76%` recall** (`412/413` TP, `F1 = 0.7153` vs `0.4338` local-only).
- **Fair end-to-end coding-agent eval (15 unseen tasks across `chi`, `gin`, `ripgrep`, identical neutral prompt, `--max-turns 25`, zero coaching):**
  - Full `grasp` used **`-7.9%` fewer tokens** (`8.97M → 8.26M`), **`-3.3%` lower total cost** (`$5.67 → ~$5.48` incl. GPU), and **`-7.5%` wall time** (`75.5 s → 69.9 s`), and `grasp-local` used **`-15.0%` fewer tokens / `-14.4%` cost** (`$4.85`), both at `14/15` (`93.3%`) pass vs `bare` `15/15` (`100%`).
- **Known misses / pending items:** Uncoached `--only docs` exploration on a small 40-file Markdown corpus did not reduce tokens (`+17.3%` vs native `rg`/`Read`); clean-context panel averaged `6.88/10` (primarily remote latency & offline sandbox); user-supplied 50+ question private doc set is pending upload.

## Supported Decision Backends

Connect whichever model stack fits your workflow — local, hosted, or self-hosted:

| Backend | Wire Protocol | Default Scoring | Zero-Config Env Var |
| --- | --- | --- | --- |
| **TypeSafe AI** (`api.typesafe.ai/v1`) | `systemone` | Native `noul` / `score` / `choice` | `TYPESAFE_API_KEY` |
| **OpenRouter** (`openrouter.ai/api/v1`) | `openai-chat` | Batched JSON (`json`) or `logprobs` | `OPENROUTER_API_KEY` |
| **Local — Ollama** (`127.0.0.1:11434/v1`) | `openai-chat` | Batched JSON (`json`) or `logprobs` | — (`auth = "none"`) |
| **Local — llama.cpp (`llama-server`)** (`127.0.0.1:8080/v1`) | `openai-chat` | Calibrated `logprobs` + KV prefix cache | — (`auth = "none"`) |
| **Local / Self-Hosted — vLLM & SGLang** (`127.0.0.1:8000/v1`) | `openai-chat` | Calibrated `logprobs` + prefix cache | — (`auth = "none"`) |
| **Local — System One Server** (`127.0.0.1:8008`) | `systemone` | Native System One | — (`auth = "none"`) |
| **OpenAI / LM Studio / MLX-LM / LiteLLM / Custom** | `openai-chat` | `json` or `logprobs` | `OPENAI_API_KEY` |
| **Custom System One Gateways** | `systemone` | Native + custom route templates | `GRASP_*` |

## Installation

Install from [crates.io](https://crates.io/crates/grasp-cli) or from source (Rust 1.88+ / edition 2024):

```sh
cargo install grasp-cli
# or from a local checkout:
cargo install --path crates/grasp-cli
```

## Quick Start

### Option 1 — Interactive Setup Wizard

```sh
grasp auth
```

Pick TypeSafe AI, OpenRouter, Ollama, `llama-server`, vLLM, a local System One server, or any custom endpoint. For local servers (`ollama`, `llama-server`, `vllm`, LM Studio), `grasp auth` automatically probes `GET /v1/models` so you can select from your installed models.

### Option 2 — Zero-Config Environment Variables

When no profiles are saved in `~/.config/grasp/config.toml` (or with `--profile env`), setting a provider key in your shell works out of the box. Dotenv files are **never** auto-loaded from the working directory — pass `--env-file <path>` explicitly when needed:

```sh
# TypeSafe AI (native System One)
export TYPESAFE_API_KEY="your-key"
grasp "How are HTTP retries and rate limits handled?" .

# OpenRouter (any model via Chat Completions)
export OPENROUTER_API_KEY="your-key"
grasp "Where are bearer tokens validated before hitting a route?" .
```

### Option 3 — Local Models (No API Key)

```sh
# Ollama
grasp auth --stdin --preset ollama --model qwen2.5-coder:7b --no-verify

# llama.cpp llama-server (uses calibrated token logprobs over KV-cached state prefix)
grasp auth --stdin --preset llama-cpp --model local --scoring-mode logprobs --no-verify

# Verify connectivity + synthetic decision check
grasp doctor
```

## Usage

### Document Reranking (`grasp rerank`)

```sh
# Rerank JSONL candidate passages from stdin or --input (outputs rank, id, calibrated score)
cat candidates.jsonl | grasp rerank --query "How are HTTP retries scheduled?" --top-k 10
grasp rerank --query "How are HTTP retries scheduled?" --input candidates.jsonl --format json

# Model-off BM25 ablation (0 model calls; emits score: null)
grasp rerank --query "How are HTTP retries scheduled?" --input candidates.jsonl --local-only --format json
```

### Document Exploration (`--only docs`)

```sh
# Heading-chunked retrieval over md/mdx/rst/txt/adoc/html with document-specific decision prompts
grasp "What is the backup retention policy?" ./docs --only docs
grasp "What is the backup retention policy?" ./docs --only docs --format grep
grasp "What is the backup retention policy?" ./docs --only docs --local-only
```

### Symbol Impact, Callers & AST-Enriched Regex

```sh
# Recall + decision-model precision (disambiguates overloads, filters inert strings & invalid guards)
grasp impact request_hash . --depth 2
grasp impact parse . --target crates/grasp-core/src/config.rs:59

# Zero-model-call syntactic recall (`--local-only`, sites labeled `judged: false`)
grasp impact request_hash . --depth 2 --local-only
grasp def request_hash . --max-def-lines 0 --local-only
grasp callers request_hash,lookup . --comments --local-only

# AST-enriched regex search with enclosing symbols, code/template/string/comment tags, and ripgrep-style -g globs
grasp grep "Sha256::new" . --code-only -g '*.rs' -g '!*test*'
grasp grep "request_hash" . --docs

# Preview eligible files & byte counts without making any model calls
grasp files . --only code,config
```

### Behavioral Semantic Search

```sh
# Ranked files, calibrated probabilities, verbatim line-numbered excerpts, and symbol leads
grasp "How does cache invalidation work when files change on disk?" .

# Low-latency semantic mode or automatic exhaustive caller attachment
grasp "Where are webhook signatures verified?" . --fast
grasp "How does request_hash prevent cache collisions?" . --exhaustive

# Scope to a subdirectory, file categories, or globs
grasp "Where are webhook signatures verified?" ./packages/api --only code,config -g '!*.test.*'

# Structured JSON or compact grep output
grasp "How are database migrations loaded?" . --format json
grasp "Where are retries configured?" . --format grep

# Record a trace (mode 0600; never writes credentials, DOES include verbatim source snippets) and replay deterministically offline
grasp "Where is rate limiting enforced?" . --trace ./trace-out
grasp "Where is rate limiting enforced?" . --replay ./trace-out

# Switch between saved profiles
grasp profiles list
grasp profiles use openrouter
grasp "How are sessions refreshed?" . --profile ollama
```

## Coding-Agent Skill

Install the embedded `grasp` skill for Claude Code, Codex, or Devin (zero Node/npm dependency):

```sh
grasp skill              # interactive project install
grasp skill --global     # install user-wide
grasp skill --print      # print SKILL.md to stdout
```

## OpenAI-Compatible Scoring Modes

When using `protocol = "openai-chat"` (OpenRouter, Ollama, `llama-server`, vLLM, OpenAI, etc.), `grasp` supports two scoring modes:

- **`json` (default for OpenRouter & Ollama):** Sends one batched structured-output call (`response_format: json_schema`, with automatic fallback to `json_object` and plain JSON extraction) per decision batch. Keeps HTTP request counts low (~25–35 calls/query) and works across virtually all models.
- **`logprobs` (default for `llama-server` & `vllm`):** Places the shared repository state in an immutable prefix, warms the server's KV prefix cache on the first question, and fans out 1-token `logprobs` requests for each question to compute calibrated `Yes`/`No`, ordinal rubric, or choice probabilities. On OpenRouter, set `require_parameters = true` so routing only targets providers that support `logprobs`.

Override per run with `--scoring-mode json` or `--scoring-mode logprobs`. Note: `grasp` sends `temperature: 0.0` and `max_tokens`, so use fast non-reasoning chat models (e.g. `gpt-4.1-mini`, `qwen2.5-coder`, `gemma`, `llama-3`) rather than OpenAI `o1`/`o3`/`o4` reasoning models.

## Library Feature Flags (`grasp-core`)

`grasp-core` enables all built-in Tree-sitter grammars by default (`lang-ts`, `lang-rust`, `lang-python`, `lang-go`, `lang-astro`, `lang-c`). Library embedders can disable unused grammars via `default-features = false` and opt into only the languages they need (unsupported files cleanly fall back to line-based splitting).

## Custom Gateways, Credentials & Org Presets

Profiles live in `~/.config/grasp/config.toml` (created with `0600` permissions).

### Credential Sources

Every profile supports four authentication methods (`auth = "bearer" | "basic" | "header" | "none"`) and three secret sources:

1. `token = "..."` — stored directly in `0600` `config.toml`
2. `token_env = "OPENROUTER_API_KEY"` — read from an environment variable at runtime (no secret on disk)
3. `token_cmd = ["op", "read", "op://vault/item/token"]` — execute an external credential helper (1Password, macOS Keychain, Vault, AWS Secrets Manager, etc.)

### Custom System One Route Templates

Self-hosted System One gateways with non-standard paths (for example behind an API Gateway) can override routes directly in a profile:

```toml
default_profile = "self-hosted"

[profiles.self-hosted]
protocol = "systemone"
base_url = "https://gateway.example.com"
decision_path = "/infer/{model}"
health_path = "/inference"
whoami_path = "/infer/whoami"
model = "12b"
auth = "bearer"
token_env = "MY_GATEWAY_TOKEN"
max_state_tokens = 6200
max_concurrency = 4
timeout_ms = 28000
```

Or configure non-interactively via CLI:

```sh
printf '%s' "$MY_GATEWAY_TOKEN" | grasp auth --stdin \
  --protocol systemone \
  --base-url https://gateway.example.com \
  --decision-path "/infer/{model}" \
  --health-path "/inference" \
  --whoami-path "/infer/whoami" \
  --model 12b \
  --max-state-tokens 6200 \
  --concurrency 4 \
  --timeout-ms 28000 \
  --profile self-hosted
```

### User / Organization Provider Templates (`providers.toml`)

Drop custom provider templates into `~/.config/grasp/providers.toml` to surface internal or self-hosted endpoints at the top of `grasp auth` and via `--preset <id>`:

```toml
[[providers]]
id = "internal-gateway"
label = "Internal System One Gateway"
hint = "Self-hosted /infer/{model} endpoint with Bearer auth"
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
default_profile_name = "internal-{model}"
```

## Exit Codes

- `0`: Complete search
- `1`: Fatal CLI, configuration, authentication, invalid-root, or offline-endpoint error
- `2`: Incomplete search returning partial results (`--timeout`, `--max-requests`, unreadable files, or transient provider errors)
- `130`: Interrupted (`SIGINT`)

## License

Licensed under the [Apache License, Version 2.0](LICENSE).
