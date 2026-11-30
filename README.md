# grasp

<p align="center"><img src="assets/hero.gif" alt="Two-beat real sealed-holdout demo of grasp: Track B document reranking on BEIR TREC-COVID (+10.7 macro nDCG@10 over BM25, 2.9s p50, $0.018/1k) and Track A model-judged call-site filtering on gin (-70% false sites at 99.8% compiler-verified recall)" width="100%"></p>

Fast, clean-room Rust CLI (`grasp`) and library (`grasp-core`) for **decision-model retrieval, reranking, and semantic code/document judgment** powered by any **System 1** or **OpenAI-compatible** decision model.

`grasp` pairs a fast local Rust recall pass (parallel directory walks, ripgrep-style `-g`/`--glob`, Tree-sitter declaration parsing across TypeScript/TSX/JavaScript/Rust/Python/Go/Astro/C, heading-aware document chunking, and lexical candidate harvesting) with batched decision-model scoring and judgment so coding agents and developers get verbatim, line-numbered excerpts without synthetic scores or repo-specific heuristics.

## Where `grasp` Is Strong — and Where It Isn't Yet

Every number below comes from **single-shot sealed holdouts** (`c2c83a2`, frozen before tuning, zero post-hoc holdout refitting):

- **Strong today:**
  - **Document & passage reranking (`grasp rerank`):** **`0.4244`** macro `nDCG@10` across 230 official BEIR holdout queries (`+10.74` pts over BM25, strictly above BM25 on `4/4` datasets), beating `BAAI/bge-reranker-v2-m3` (`0.4007`, `+2.37` pts) and `claude-haiku-4-5` listwise (`0.3868`, `+3.76` pts) in **`2.76–2.96 s` p50** per 100 passages at **`$0.0178 / 1k`** (`34×` cheaper & `17×` faster than LLM listwise), with **`0.0386`** pooled 10-bin ECE.
  - **Unseen behavioral code discovery (`grasp "<question>"`):** **`100%`** Must-Find Recall (`25/25`), **`0.9233`** MRR (`22/25` Rank-1), and **`0.0388`** 10-bin ECE (`1,488` judgments, `0` synthetic scores) across 4 unseen OSS repos (`ripgrep`, `gin`, `chi`, `zod`).
  - **Call-site noise reduction (`grasp impact` / `grasp callers`):** cuts **`69.7%`** of false positives (`1,078 → 327` FP; **`+28.05 pp`** precision lift from `27.70% → 55.75%`) at **`99.76%` recall** (`412/413` TP) against exact `go/types` + `cargo check` compiler ground truth — plus an instant `< 100 ms` `--local-only` syntactic mode when offline.
- **Mixed or honest misses:**
  - **Fair E2E coding agents on small/medium repos (`15` unseen tasks, `111–231` files, neutral prompt, 25 turns, Sonnet):** modest savings (`-15.0%` tokens / `-14.4%` cost with `--local-only`; `-7.9%` tokens / `-3.3%` total cost incl. GPU / `-7.5%` wall with full `grasp`), but **`14/15` (`93.3%`)** pass vs **`15/15` (`100%`)** `bare` (both `grasp` arms missed `chi-03-notfound`).
  - **Same-package & interface overload disambiguation:** overall site-judgment **`F1 = 0.7153`** (`chi 0.841`, `gin 0.811`, `ripgrep 0.373`) misses the `0.92` F1 target because the 12B model prioritizes `99.8%` recall over dropping ambiguous sites without inter-procedural type bindings.
  - **Small-folder document exploration (`--only docs` on 40 Markdown files):** used **`+17.3%` more tokens** (`3.57M` vs `3.04M`) than native `rg + Read` at equal `77.8%` citation hit and `11.1%` cross-family correctness (`9` unseen `nfcorpus/test` queries; 50+ Q private doc eval pending).
  - **Cold remote latency & offline sandboxes:** clean-context unseen-repo panel averaged **`6.88 / 10`** (cold remote semantic queries take `23.3 s` p50 on one L40S GPU; network-jailed sandboxes break remote semantic queries, and `--local-only` does not yet apply to general code semantic queries).
  - **Calibration under extreme prior shift:** Dev-fitted docs calibration (`~2.2%` Dev positive rate) achieves **`0.0118`** ECE across sparse-qrel holdouts and **`0.0386`** pooled, but **`0.2201`** on `42%`-positive TREC-COVID (`19×` prior shift; override via `[profiles.<name>.calibration]`).

## Verified Holdout Scoreboard

<table>
<tr>
<td><img src="assets/claims/doc-rerank.gif" alt="BEIR sealed holdout document reranking: grasp rerank scores 0.424 macro nDCG@10 (+10.7 over BM25 0.317, 4/4 datasets strictly above BM25), beating bge-reranker-v2-m3 (0.401) and claude-haiku-4-5 listwise (0.387) at 2.9s p50 and $0.018 per 1k passages"></td>
<td><img src="assets/claims/site-precision.gif" alt="Compiler-verified call-site judgment across 41 unseen tasks and 1,491 sites: grasp cuts 69.7% of false positives (1,078 to 327 FP, +28.1 pp precision lift to 55.8%) at 99.8% recall (412/413 TP), F1 0.72 vs 0.43 local-only, while missing the 0.92 F1 target on same-package and interface overloads"></td>
</tr>
<tr>
<td><img src="assets/claims/calibration.gif" alt="Unseen code retrieval and 10-bin calibration error: 100% must-find recall (25/25), 0.923 MRR (-0.7 pp vs 0.93 target), 0.039 code ECE, 0.039 pooled docs ECE (0.012 sparse-3, 0.220 TREC-COVID under 19x prior shift), and 0 synthetic scores"></td>
<td><img src="assets/claims/honest-tradeoffs.gif" alt="Fair 15-task E2E coding-agent holdout and honest misses: bare 15/15 at 8.97M tokens ($5.67), grasp --local-only 14/15 at 7.63M (-15%, $4.85), full grasp 14/15 at 8.26M (-8%, ~$5.48 incl. GPU); misses: +17% tokens on 40-file --only docs and 6.88/10 clean-context panel"></td>
</tr>
</table>

| Track | Sealed Holdout Benchmark | Measured Result (`c2c83a2`) | Target | Status |
| --- | --- | --- | --- | --- |
| **Docs** | BEIR rerank (`230` q / `23k` passages, frozen BM25 top-100) | Macro `nDCG@10` **`0.4244`** (`+10.74` vs BM25 `0.3170`, 4/4 > BM25; beats BGE `0.4007` & Haiku `0.3868`) | `>= BM25 + 8`, 4/4, within 2 of BGE | **PASS** |
| **Docs** | Rerank latency & cost (`ml.g6e.2xlarge`) | **`2.76–2.96 s`** wall p50 (`2.41–2.53 s` GPU) / 100 · **`$0.0178 / 1k`** (`34×` cheaper / `17×` faster than Haiku) | `<= 3.0 s` p50 | **PASS** |
| **Docs** | Rerank calibration (`systemone_12b_docs`, Dev-CV fit) | Pooled 10-bin ECE **`0.0386`** (`[0.0354, 0.0420]`, sparse-3 **`0.0118`**; `0.2201` on `42%`-pos TREC-COVID) | `< 0.05` | **PASS** (caveated on shift) |
| **Docs** | Uncoached `--only docs` exploration (`9` `nfcorpus/test` q, 40 files) | **`+17.3%`** tokens (`3.57M` vs `3.04M`) at equal `77.8%` citation hit & `11.1%` correctness | `<= -30%` tokens | **MISS** |
| **Code** | Compiler-verified site precision (`41` tasks / `1,491` sites, `go/types` + `cargo check`) | **`+28.05 pp`** precision (`27.70% → 55.75%`, `-69.7%` FP) at **`99.76%`** recall (`412/413` TP) | `>= +15 pp` @ `>= 98%` R | **PASS** |
| **Code** | Compiler-verified site overall F1 | **`F1 = 0.7153`** (`+28.15 pp` vs local `0.4338`; `chi 0.84`, `gin 0.81`, `ripgrep 0.37`) | `>= 0.92` | **MISS** |
| **Code** | Unseen semantic retrieval & calibration (`25` q, `ripgrep`/`gin`/`chi`/`zod`) | **`1.0000`** recall (`25/25`), **`0.0388`** ECE (`[0.0343, 0.0452]`, `1,488` judgments, `0` fakes), `0.9233` MRR | `>=0.90` R, `<0.04` ECE, `>=0.93` MRR | **PASS** (R/ECE) · **MISS** (MRR `-0.67 pp`) |
| **Code** | Fair E2E coding-agent holdout (`15` tasks, neutral prompt, 25 turns, Sonnet) | Full `grasp` `-7.9%` tok / `-3.3%` total cost / `-7.5%` wall; `--local-only` `-15.0%` tok / `-14.4%` cost; both `14/15` vs `bare` `15/15` | Beat `bare` on pass or total cost | **PARTIAL** |
| **Code** | Clean-context unseen-repo panel (`ripgrep`, `gin`, `zod`, zero hints) | **`6.88 / 10`** mean (`7.5/10` Claude on `gin`; `6.0–7.0/10` Codex under network-jailed sandbox) | `>= 8.5 / 10` | **MISS** |

Full per-dataset, per-repo, and per-task tables (including every loss and baseline) are published in [BENCHMARKS.md](BENCHMARKS.md), [evals/docs/REPORT.md](evals/docs/REPORT.md), and [evals/code/REPORT.md](evals/code/REPORT.md); per-asset provenance is in [assets/README.md](assets/README.md).

## How It Works

<p align="center"><img src="assets/how-it-works.gif" alt="Illustrative 3D overview of the three-stage grasp pipeline: local Rust recall across 6,593 files, decision-model judgment over candidates, and calibrated ranked output with excerpts and symbol leads" width="100%"></p>

1. **Local Rust recall pass (0 model calls):** walk the repository or document tree, drop ignored and secret-bearing files, and harvest lexical/AST code candidates (`grasp impact --local-only`, `grasp callers --local-only`, `grasp grep`) or heading-chunked document passages.
2. **Decision model precision & ranking:** batch harvested or piped candidates into KV-cached requests to a System One or OpenAI-compatible decision model for document reranking (`grasp rerank`), semantic relevance scoring (`grasp "<question>"`), and call-site filtering (`grasp impact`, `grasp callers`).
3. **Transparent provenance:** every numeric score comes directly from the decision model (calibration scoped strictly per `(protocol, model, domain)`, defaulting to identity). Unjudged local-only or AST-closure attachments are explicitly marked `score: null`.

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
