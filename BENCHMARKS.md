# Benchmarks

What `grasp` was measured to do, how, and where the evidence stops.

> **Retraction & Re-evaluation Notice (Phase 0 of `goal.md`):**
> Earlier `v0.2.0` claims (`+40 pp` / `-87%` tokens on `frontier_hard_bench.py`, "100% vs 15.6% caller completeness", and "zero holdout leakage" `0.0297` ECE) were retracted because: (1) `frontier_hard_bench.py` used a 4-turn cap and arm-specific command coaching on deterministic outputs without exercising the decision model, (2) "100% caller completeness" was measured against stripped `rg` text matches rather than compiler-verified semantics, and (3) the 5-query Tier-1 holdout was observed across rounds before refitting calibration (`±0.02` sample noise).
>
> The **only** currently retained empirical measurements below are the original 9-PR and 5-PR Tier-2 coding-agent runs and the 18-query Tier-1 retrieval numbers (labeled transparently as **in-sample / development-observed**, not sealed holdout). New sealed holdout evaluations for both code and documents are governed by [goal.md](goal.md) and will be reported in `evals/code/REPORT.md` and `evals/docs/REPORT.md` once completed.

## Setup

- **Tier-1 & Tier-2 Repository:** a private TypeScript/TSX/Astro monorepo (**6,593** eligible files).
- **Decision model:** a 12B System One decision model on one NVIDIA L40S GPU (AWS `ml.g6e.2xlarge`), concurrency 4.
- **Coding-agent PR benchmark (Tier 2):** real historical multi-file pull requests replayed in clean
  worktrees at the parent commit (`bare` vs `subagent` vs `grasp` vs `hybrid`).

## 1. Lower cost than Explore subagents and `bare` on multi-file PRs, same 9/9 pass rate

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
  single-GPU decision-model inference; the local Rust pass takes under a second (section 4).

## 3. Smaller models pass more tasks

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

## 4. The local pass takes under a second

Walking the repository, filtering ignored and secret-bearing files, BM25, Tree-sitter declaration
parsing, and the import graph took **837 ms median** (`867 ms` mean) across all 6,593 files over
the 18 Tier-1 queries, measured by replaying the recorded traces with `--replay` (zero network
calls, bit-identical outputs).

## 5. Saying what was not checked matters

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

## 5. Tier-1 retrieval quality (in-sample observed across 18 queries)

All 18 pinned Tier-1 queries across 6,593 files (note: all 18 queries were observed across development rounds, so treat these strictly as regression guardrails rather than sealed holdout generalization; sealed unseen-repo holdouts are tracked separately in `evals/code/REPORT.md`):

| Run | Must-find recall | MRR (Rank-1) | Span recall | Requests/q | Mean wall |
| --- | ---: | ---: | ---: | ---: | ---: |
| R0 (baseline) | 0.940 | 0.903 | 0.857 | 64.7 | 51.6 s |
| R8 (pre-release) | 0.912 | 0.963 | 0.892 | 29.6 | 26.4 s |
| `v0.1.0` (`8efd744`) | 0.898 | 0.944 | 0.859 | 25.2 | 21.5 s |
| Current (`hc21-pinned-all18`) | 0.958 | 1.000 | 0.933 | 31.7 | 29.2 s |

## Limitations

- Semantic retrieval latency on cold queries depends on how the decision model is served (`5.6–29 s`
  on one L40S GPU); cached semantic repeats return in `~0.07–0.09 s`.
- Task sets (`18`, `9`, `5`) are small single-repo suites run once per arm; differences of one task
  are within single-run noise.
- Agent costs are list-price estimates reported by each agent CLI; GPU costs are estimates.
