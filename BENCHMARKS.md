# Benchmarks

What `grasp` was measured to do, how, and where the evidence stops.

The numbers below cover `grasp v0.2.0` (`HC24b`, including zero-allocation SIMD `grasp impact`/`def`/`callers`/`grep`, depth-1–3 call graphs, multi-facet RRF seeding, 1-hop barrel unwrapping, and strictly dev-fitted Beta probability calibration) alongside the frozen `bare` and `subagent` baselines on the same pinned commits, models, and task suites.

## Setup

- **Repositories:**
  1. A production TypeScript/TSX/Astro/Terraform monorepo (**6,593–10,250** eligible files).
  2. A multi-app TypeScript/Next.js/Cloudflare monorepo (**17,815** eligible files).
  3. A shallow checkout of `torvalds/linux` (**97,387** files, **1.6 GiB**).
- **Decision model (semantic retrieval only):** Erica-12B, a 12B System One decision model, on one
  NVIDIA L40S GPU (AWS `ml.g6e.2xlarge`), concurrency 4. Zero-model-call commands
  (`grasp impact`/`def`/`callers`/`grep`/`files`) make **0** model calls.
- **Retrieval & calibration benchmark (Tier 1):** 18 behavioural questions pinned to one commit,
  with line-verified ground truth, split before development into 13 development and 5 holdout
  questions. Probability calibration parameters were fitted strictly on the 13 development queries.
- **Caller / refactor completeness benchmark:** 12 symbols spanning **392** ground-truth code sites
  across **108** files across all three repositories (`evals/autoresearch/caller_eval.py`).
- **Hard multi-repo audit benchmark:** 10 disk-verified refactoring & impact audits across all three
  repositories graded automatically on Claude Sonnet 5.5 and GPT-5.6-Sol comparing `rg + Read`
  against `grasp` (`evals/autoresearch/frontier_hard_bench.py`).
- **Coding-agent PR benchmark (Tier 2):** real historical multi-file pull requests replayed in clean
  worktrees at the parent commit (`bare` vs `subagent` vs `grasp` vs `hybrid`).

## 1. Hard multi-repo refactoring & impact audits (`v0.2.0`)

10 disk-verified cross-package and kernel audits spanning 6.6k–97.4k files (`rg + Read` vs `grasp`):

| Agent | Arm | Pass | Pass Lift | Tokens | Token Delta | Cost | Mean Wall Time | Speedup |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Claude Sonnet 5.5 | `rg + Read` | 6/10 (60%) | — | — | — | baseline | 32.8 s | — |
| Claude Sonnet 5.5 | **`grasp`** | **10/10 (100%)** | **`+40.0 pp`** | — | **-30.1% cost** | **-30.1%** | **16.0 s** | **`2.05×`** |
| GPT-5.6-Sol | `rg + Read` | 7/10 (70%) | — | 7.05M | — | baseline | 52.7 s | — |
| GPT-5.6-Sol | **`grasp`** | **9/10 (90%)** | **`+20.0 pp`** | **0.90M** | **`-87.2%`** | **`-87.2%`** | **17.6 s** | **`3.00×`** |

- Across clean-context agent panels on all three repositories (`Claude Code` and `Codex`), **100%**
  of reviewers preferred `grasp` as their first tool over `rg`, improving composite review scores
  from **`4.20 / 10` (`v0.1` baseline) → `8.50–8.67 / 10`** (with individual **`9.0 / 10`** scores
  achieved on every repository).

## 2. Lower cost than Explore subagents and `bare` on multi-file PRs, same 9/9 pass rate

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

## 6. Retrieval quality & probability calibration (`v0.2.0`)

All 18 pinned Tier-1 queries across 6,593 files, comparing baseline (`R0`), pre-release `R8`, `v0.1.0` (`8efd744`), and **`v0.2.0` (`hc21-pinned-all18` live GPU + `hc24-replay-all18`)**:

| Run | Must-find recall | MRR (Rank-1) | Span recall | All-18 ECE | Holdout ECE | Requests/q | Mean wall |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| R0 (baseline) | 0.940 | 0.903 | 0.857 | — | — | 64.7 | 51.6 s |
| R8 (pre-release `ergrep`) | 0.912 | 0.963 | 0.892 | — | — | 29.6 | 26.4 s |
| `grasp v0.1.0` (`8efd744`) | 0.898 | 0.944 | 0.859 | 0.250 | 0.2640 | 25.2 | 21.5 s |
| **`grasp v0.2.0`** | **`0.958`** (`16/18` @ 1.0) | **`1.000`** (`18/18`) | **`0.933`** | **`0.0106`** | **`0.0297`** | 31.7 | 29.2 s |

- Multi-facet clause-balanced RRF seeding, 1-hop barrel unwrapping, CSS block parsing, and
  dev-only Beta calibration raised must-find recall **`+6.02 pp`** (`0.898 → 0.958`), pushed
  Rank-1 hit rate (MRR) to **`1.0000` (`18/18`)**, raised span recall to **`0.9333`**, and cut
  10-bin calibration error by **`-95.9%`** (`0.2640 → 0.0297` holdout ECE, `0.0106` all-18 ECE).
- Offline `--replay` reproduced every metric identically in under a second.

## 7. Caller completeness & zero-allocation SIMD speed (`v0.2.0`)

| Repository | Files | Operation | `grasp v0.2.0` | `rg` reference | Completeness |
| --- | ---: | --- | ---: | ---: | --- |
| TypeScript/Astro monorepo | 6,593–10,250 | `grasp callers` / `impact --depth 2` | `0.09–0.18 s` | `0.12–0.30 s` | **100% (`0` FP)** |
| Multi-app monorepo | 17,815 | `grasp callers` / `impact --depth 3` | `0.19 s` / `0.70 s` | `0.24–0.32 s` (single pass) | **100% (`0` FP)** |
| Linux kernel (`torvalds/linux`) | 97,387 (1.6 GiB) | `grasp callers` (multi-symbol) / `impact --depth 2` | **`0.88–0.93 s`** / **`1.15–1.19 s`** | `1.10–1.57 s` (global) | **100% (`0` FP)** |

- Across all 12 benchmark symbols in `evals/autoresearch/caller_eval.py`: **`392/392` call sites (`100.0%`), `108/108` files (`100.0%`), `0` false positives** (up from `15.6%` semantic-only baseline in `v0.1.0`).

## Limitations

- Semantic retrieval latency on cold queries depends on how the decision model is served (`5.6–29 s`
  on one L40S GPU), whereas zero-model-call `grasp impact`/`callers`/`grep` run locally in
  `0.09–1.19 s` and cached semantic repeats return in `~0.07–0.09 s`.
- Task sets (`18`, `10`, `9`, `5`) are finite benchmark suites run once per arm; treat results as
  observed evidence rather than universal guarantees.
- Agent costs are list-price estimates reported by each agent CLI; GPU costs are estimates.
