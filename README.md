# grasp

<p align="center"><img src="assets/hero.gif" alt="grasp showing instant zero-model-call AST impact analysis (grasp impact request_hash --depth 2) and calibrated semantic code retrieval on its own repository: 100% call sites, 95.8% must-find recall, 1.00 MRR, -87% tokens on hard multi-repo audits" width="100%"></p>

Fast, clean-room Rust CLI (`grasp`) and library (`grasp-core`) for **instant AST-enriched symbol impact, caller & regex analysis (0 model calls)** and **calibrated semantic code retrieval** powered by any **System 1** or **OpenAI-compatible** decision model.

`grasp` pairs a zero-allocation SIMD local Rust engine (parallel directory walks, ripgrep-style `-g`/`--glob`, native Tree-sitter parsing across TypeScript/TSX/JavaScript/Rust/Python/Go/Astro/C, depth 1–3 call graphs, guard/reachability analysis, and exact barrel/`package.json`/hook linking) with Beta-calibrated decision-model retrieval (`0.958` must-find recall, `1.000` MRR, `0.011` ECE) so coding agents and developers get complete, line-numbered verbatim packets in a single call.

## How It Works

<p align="center"><img src="assets/how-it-works.gif" alt="Isometric animation: a 6,593-file repository, a local Rust pass that picks candidates, a decision model that scores them, and six ranked files with excerpts handed to the coding agent" width="100%"></p>

1. **Instant zero-model-call AST pass (`~0.02–1.2 s`, even on the 97,387-file Linux kernel):** `grasp impact`/`def`, `grasp callers`, and `grasp grep` scan code, configs, `.hbs` templates, and docs with zero-allocation thread-local buffers and SIMD prefilters, returning full line-numbered definitions, 100% AST/comment-filtered call sites, depth-2/3 wrappers, enclosing guards, package/barrel exports, tests, and applicable `AGENTS.md` files.
2. **Calibrated semantic retrieval (when you don't know the symbol names):** a sub-second local BM25 + Tree-sitter + import-graph pass selects candidates, and a small decision model scores them in batches with Beta-calibrated probabilities (`ECE 0.011` all / `0.0297` holdout).
3. **One compact packet for your agent:** ranked files, verbatim line-numbered excerpts, `name@start-end` leads, and explicit exhaustiveness cues. Your coding agent reasons, edits, and tests instead of burning turns on `rg` + `Read` loops.

## Results

<table>
<tr>
<td><img src="assets/claims/tokens.gif" alt="Same tasks, far fewer tokens: GPT-5.6-Sol used 87% fewer tokens (7.05M to 0.90M, 3.0x faster) on 10 hard multi-repo audits, and 27% (Sonnet 5.5) to 31% (GPT-5.6-Sol) fewer tokens than Explore subagents on 9 multi-file PRs"></td>
<td><img src="assets/claims/frontier-lift.gif" alt="Frontier models pass more audits: Sonnet 5.5 rose from 6/10 to 10/10 (+40 points, 2.05x faster) and GPT-5.6-Sol from 7/10 to 9/10 (+20 points, 3.0x faster) across 10 multi-repo refactoring and impact audits"></td>
</tr>
<tr>
<td><img src="assets/claims/completeness.gif" alt="100% call sites, calibrated recall: 100% call-site completeness (392/392 sites, 0 false positives), 1.00 MRR (18/18 Rank-1 hits), 95.8% must-find recall (+6.0 points vs v0.1), 0.011 ECE (0.0297 holdout), and 0.89s sweeps on 97,387 Linux kernel files"></td>
<td><img src="assets/claims/smaller-models.gif" alt="Smaller models do better: Claude Haiku 4.5 went from 4/9 to 5/9 tasks and GPT-5.6-Luna from 8/9 to 9/9 across 9 multi-file PRs with zero timeouts"></td>
</tr>
</table>

Measured across three codebases (a 6,593-file TypeScript/Astro monorepo, a 17,815-file multi-app monorepo, and a 97,387-file Linux kernel checkout) with verified disk ground truth. [BENCHMARKS.md](BENCHMARKS.md) has the exact setup, every table, and the limitations.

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

### Instant Zero-Model-Call Commands (No API Key Required)

```sh
# Full symbol definition + 100% AST-filtered callers + depth 1–3 wrappers + guards + exports + tests + AGENTS.md
grasp impact request_hash . --depth 2
grasp impact symA,symB . --depth 3 --grep 'header-name' --docs --comments

# Alias `def` for full untruncated definition + impact packet
grasp def request_hash . --max-def-lines 0

# Single-pass 100% code definitions, imports, and call sites (+ string bindings & optional --comments)
grasp callers request_hash,lookup . --comments
grasp callers request_hash . --format grep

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
