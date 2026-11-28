# Benchmarks

What `grasp` was measured to do, how, and where the evidence stops.

The `grasp` / `hybrid` runs below were re-executed on the current `grasp` release build (`8efd744`,
after the post-release agent-UX, determinism, and structural latency passes) against the frozen
`bare` and `subagent` baselines on the same pinned commits, models, and task suites. They cover
one repository, one decision model, and small task sets; read them as observed results, not
guarantees.

## Setup

- **Repository:** a private production TypeScript/TSX/Astro/Terraform monorepo with **6,593**
  eligible code and config files.
- **Decision model:** Erica-12B, a 12B System One decision model, on one NVIDIA L40S GPU
  (AWS `ml.g6e.2xlarge`), concurrency 4.
- **Retrieval benchmark (Tier 1):** 18 behavioural questions pinned to one commit, with
  line-verified ground truth, split before development into 13 development and 5 holdout questions.
  The holdout set was not inspected during tuning.
- **Coding-agent benchmark (Tier 2):** real historical multi-file pull requests, each replayed in a
  clean worktree at the parent commit with a prompt that does not reveal the solution. A run passes
  when the pull request's own tests and the package type-check pass. Every task was checked to fail
  at the parent and pass at the merged commit.
- **Arms:** `bare` (search, glob and read only), `subagent` (Explore subagent, no `grasp`), `grasp`
  (no subagents), `hybrid` (Explore subagent told to start with `grasp`).
- **Cost:** coding-agent cost is the agent's own billed tokens, including failed runs. The decision
  model's GPU time is reported separately as an estimate (active seconds at the on-demand rate of
  about $2.24/hour); it excludes idle time.

## 1. Lower cost than Explore subagents and `bare`, same 9/9 pass rate

9 pull requests, one run per arm.

| Agent | Arm | Pass | Agent cost | Tokens | `grasp` calls | Mean wall time | 1st edit |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Claude Sonnet 5.5 | bare | 9/9 | $1.96 | 4.88M | 0 | 64.2 s | 22.8 s |
| Claude Sonnet 5.5 | subagent | 9/9 | $2.91 | 5.52M | 0 | 123.2 s | 77.7 s |
| Claude Sonnet 5.5 | **grasp** | **9/9** | **$1.66** | **4.05M** | **9** | **99.3 s** | **55.8 s** |
| Claude Sonnet 5.5 | hybrid | 9/9 | $2.76 | 6.18M | 10 | 131.5 s | 72.6 s |
| GPT-5.6-Sol (medium) | bare | 9/9 | $8.78 | 20.72M | 0 | 149.8 s | 45.6 s |
| GPT-5.6-Sol (medium) | subagent | 9/9 | $12.22 | 25.47M | 0 | 229.0 s | 118.2 s |
| GPT-5.6-Sol (medium) | **grasp** | **9/9** | **$8.01** | **17.57M** | **12** | **185.1 s** | **98.4 s** |

- Against Explore subagents, `grasp` cut agent cost by **43.0%** with Claude and **34.5%** with
  Codex, cut tokens by **26.7%** (Claude) and **31.0%** (Codex), and cut mean wall time by
  **23.9 s** (Claude) and **43.9 s** (Codex) at the same 9/9 pass rate.
- Against `bare`, `grasp` cut agent cost by **15.3%** with Claude and **8.8%** with Codex, and
  cut agent tokens by **17.0%** (Claude) and **15.2%** (Codex). Claude issued exactly **1.0**
  `grasp` call per task (`9` total, `5.8` turns to first edit vs `7.1` on `bare`), and Codex
  dropped from `19` calls (`229.4 s`, `$8.98`) on pre-release `ergrep` to **`12` calls (`185.1 s`,
  `$8.01`)**.
- Estimated decision-model GPU time: **$0.20** for the 9 Claude tasks (`$0.02`/task, 323 active s)
  and **$0.34** for the 9 Codex tasks (`$0.04`/task, 546 active s). Even including GPU time,
  total cost (`$1.86` Claude, `$8.35` Codex) stayed below `bare` (`$1.96`, `$8.78`) and saved
  **36.1%** (Claude) and **31.7%** (Codex) against Explore subagents.
- `grasp` remained slower than `bare` in wall time because >95% of each query's cold latency is
  single-GPU decision-model inference; the local Rust pass takes under a second (section 3).

## 2. Smaller models pass more tasks

The same 9 pull requests.

| Model | Arm | Pass | Agent cost | Tokens | Mean wall time |
| --- | --- | ---: | ---: | ---: | ---: |
| Claude Haiku 4.5 | bare | 4/9 | $6.28 | 46.09M | 291.2 s |
| Claude Haiku 4.5 | **grasp** | **5/9** | $6.39 | 46.61M | 340.1 s |
| GPT-5.6-Luna (low) | bare | 8/9 | $0.77 | 11.17M | 55.6 s |
| GPT-5.6-Luna (low) | **grasp** | **9/9** | $0.78 | 11.65M | 86.7 s |

- Both smaller models gained one task (+11.1 points) with `grasp`, with zero timeouts (one Haiku
  `bare` run timed out). With nine tasks and one run per arm, that is one task flipping, not a
  statistically established lift; Haiku agent-token spend varied noticeably across single runs
  (`$4.47` / `31.2M` on the earlier `ergrep` run vs `$6.39` / `46.6M` here).
- Estimated GPU time: `$0.29` (Haiku, 16 calls) and `$0.42` (Luna, 14 calls).
- Frontier models (Sonnet 5.5, GPT-5.6-Sol) showed no pass-rate lift on these 9 tasks: they
  recover from weak first discovery by spending more tokens and turns.

## 3. The local pass takes under a second

Walking the repository, filtering ignored and secret-bearing files, BM25, Tree-sitter declaration
parsing, and the import graph took **837 ms median** (`867 ms` mean) across all 6,593 files over
the 18 Tier-1 queries, measured by replaying the recorded traces with `--replay` (zero network
calls, bit-identical outputs).

## 4. Saying what was not checked matters

On 5 harder pull requests that each touch 3–5 packages (`evals/tier2/america-hard-tasks.json`),
GPT-5.6-Luna (low reasoning) first dropped from 3/5 with `bare` to 1/5 on pre-release `ergrep`
before non-exhaustiveness cues and overflow leads were added. With current `grasp`:

| Model | Arm | Pass | Agent cost | Tokens | Mean wall time |
| --- | --- | ---: | ---: | ---: | ---: |
| GPT-5.6-Luna (low) | bare | 3/5 | $0.46 | 6.91M | 60.8 s |
| GPT-5.6-Luna (low) | **grasp** | **3/5** | **$0.47** | **7.23M** | 103.5 s |
| Claude Sonnet 5.5 | bare | 4/5 | $1.17 | 3.09M | 118.2 s |
| Claude Sonnet 5.5 | **grasp** | 3/5 | **$1.08** | **2.88M** | 155.5 s |

- GPT-5.6-Luna held **3/5** (level with `bare`) at near-identical cost (`$0.47` vs `$0.46`) and
  down from `$0.54` / `8.62M` tokens on the earlier `ergrep` run.
- Claude Sonnet 5.5 cut cost (`$1.08` vs `$1.17` `bare`, `$1.30` old `ergrep`), tokens (`2.88M` vs
  `3.09M` `bare`, `4.01M` old `ergrep`), and wall time (`155.5 s` vs `219.1 s` old `ergrep`),
  scoring 3/5 on this single run (one failing task passed all unit tests and missed one type check
  vs 4/5 on `bare` / old `ergrep`).

## 5. Retrieval quality

All 18 Tier-1 queries across 6,593 files, from the first hybrid baseline (`R0`) through the
pre-release `R8` build to current `grasp` (`8efd744`, after compact Stage-1/2 payloads, single
combined Stage-3 criterion, and multi-file batched Stage-3 selection):

| Run | Must-find recall | MRR | Span recall | Requests/query | Input tokens/query | Mean wall time | p50 wall time |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| R0 (baseline) | 0.940 | 0.903 | 0.857 | 64.7 | 218.1k | 51.6 s | 51.9 s |
| R8 (pre-release `ergrep`) | 0.912 | 0.963 | 0.892 | 29.6 | 110.8k | 26.4 s | 26.9 s |
| **`grasp` (`8efd744`)** | **0.898** | **0.944** | **0.859** | **25.2** | **91.9k** | **21.5 s** | **21.2 s** |

- Current `grasp` cut requests by **61%** vs R0 (**-15%** vs R8), input tokens by **58%** vs R0
  (**-17%** vs R8), and median wall time by **59%** vs R0 (**-21%** vs R8, `26.9 s → 21.2 s`),
  returning a must-find file at rank #1 on 16/18 queries (any relevant file #1 on 17/18) and
  achieving 100% must-find recall on 13/18 queries.
- Offline `--replay` reproduced every metric identically in `837 ms` median (`867 ms` mean).

## Limitations

- One private repository and one decision model; results on other codebases and models will differ.
- Small task sets (9 and 5) with one run per arm; differences of one task are within single-run
  noise.
- Agent costs are list-price estimates reported by each agent CLI. GPU costs are estimates.
- `grasp` is still slower than plain `rg` in wall time on cold queries; its latency depends on how
  the decision model is served, while cached repeat queries return in ~0.07–0.09 s.
