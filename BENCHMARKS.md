# Benchmarks

What `grasp` was measured to do, how, and where the evidence stops. Every number in the README
artwork and the social assets comes from this page.

The measurements were taken on pre-release builds of this retrieval pipeline under its internal
name (`ergrep`), before the open-source release. They cover one repository, one decision model and
small task sets; read them as observed results, not guarantees.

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

## 1. Lower cost than Explore subagents, same pass rate

9 pull requests, one run per arm.

| Agent | Arm | Pass | Agent cost | Tokens | Mean wall time |
| --- | --- | ---: | ---: | ---: | ---: |
| Claude Sonnet 5.5 | bare | 9/9 | $1.96 | 4.88M | 64.2 s |
| Claude Sonnet 5.5 | subagent | 9/9 | $2.91 | 5.52M | 123.2 s |
| Claude Sonnet 5.5 | **grasp** | **9/9** | **$1.67** | **4.13M** | 110.4 s |
| Claude Sonnet 5.5 | hybrid | 9/9 | $2.64 | 5.23M | 149.4 s |
| GPT-5.6-Sol (medium) | bare | 9/9 | $8.78 | 20.72M | 149.8 s |
| GPT-5.6-Sol (medium) | subagent | 9/9 | $12.22 | 25.47M | 229.0 s |
| GPT-5.6-Sol (medium) | **grasp** | **9/9** | **$8.98** | 20.77M | 229.4 s |

- Against Explore subagents, `grasp` cut agent cost by **42.6%** with Claude and **26.5%** with
  Codex, and tokens by 25.2% and 18.5%, at the same 9/9 pass rate.
- Estimated decision-model GPU time: $0.26 for the 9 Claude tasks ($0.03 per task) and $0.55 for
  the 9 Codex tasks ($0.06 per task). Including it, the saving against subagents is 33.7% (Claude)
  and 22.0% (Codex).
- Against `bare`, Claude was 14.8% cheaper on agent cost (about even once GPU time is added);
  Codex was 2.3% more expensive. Codex sometimes issued four sequential `grasp` calls on a task,
  which erased its savings on those tasks.
- `grasp` was slower than `bare` in wall time. More than 96% of a query's latency was the decision
  model on a single GPU; the local Rust work is under a second (section 3).
- Patch quality against the merged pull requests was tied: the same 0.815 recall of non-test files
  changed in the real PR across all Claude arms.

## 2. Smaller models pass more tasks

The same 9 pull requests.

| Model | Arm | Pass | Agent cost | Tokens |
| --- | --- | ---: | ---: | ---: |
| Claude Haiku 4.5 | bare | 4/9 | $6.28 | 46.1M |
| Claude Haiku 4.5 | **grasp** | **5/9** | **$4.47** | **31.2M** |
| GPT-5.6-Luna (low) | bare | 8/9 | $0.77 | 11.2M |
| GPT-5.6-Luna (low) | **grasp** | **9/9** | $0.79 | 11.9M |

- Both models gained one task (+11.1 points). With only nine tasks and one run per arm, that is one
  task flipping, not a statistically established lift.
- Haiku used 32% fewer tokens and cost 29% less with `grasp`; one of its `bare` runs timed out.
- Frontier models (Sonnet 5.5, GPT-5.6-Sol) showed no pass-rate lift: they recover from weak first
  discovery by spending more tokens and turns.

## 3. The local pass takes under a second

Walking the repository, filtering ignored and secret-bearing files, BM25, Tree-sitter declaration
parsing and the import graph took **809–814 ms** across all 6,593 files, measured by replaying a
recorded run with `--replay` (no network calls).

## 4. Saying what was not checked matters

On 5 harder pull requests that each touch 3–5 packages, GPT-5.6-Luna (low reasoning) first dropped
from 3/5 with `bare` to 1/5 with `grasp`. It had treated the ranked result as a complete list of call
sites and skipped the exhaustive search; one missing caller had been scored 0.82 and cut by the
result cap.

Two changes fixed it: high-scoring overflow files are kept as one-line path leads, and every result
says `Ranked semantic top-K sample (not exhaustive) — pair with rg for complete symbol/caller
sweeps`. On a fresh paired re-run the model scored **3/5**, level with `bare` (+40 points against
the earlier run). Claude Sonnet 5.5 scored 4/5 in both arms of this suite.

## 5. Retrieval quality

All 18 questions, from the first hybrid baseline (R0) to the promoted configuration (R8):

| Run | Must-find recall | MRR | Span recall | Requests/query | Input tokens/query | Wall time/query |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| R0 | 0.940 | 0.903 | 0.857 | 64.7 | 218k | 51.6 s |
| **R8** | 0.912 | **0.963** | **0.892** | **29.6** | **111k** | **26.4 s** |

R8 halved requests, tokens and wall time and put a must-find file first on 17 of 18 questions, at the
cost of slightly lower must-find recall. On the holdout questions it reached 0.900 must-find recall
with 53% fewer requests.

## Limitations

- One private repository and one decision model; results on other codebases and models will differ.
- Small task sets (9 and 5) with one run per arm; differences of one task are within noise.
- Agent costs are list-price estimates reported by each agent CLI. GPU costs are estimates.
- `grasp` was not faster than plain search in these runs; its latency depends on how the decision
  model is served.
