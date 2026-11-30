# Benchmarks

What `grasp` was measured to do, how, and where the evidence stops.

> **Retraction & Honesty Policy ([goal.md](goal.md)):**
> Earlier `v0.2.0` claims (`+40 pp` / `-87%` tokens on `frontier_hard_bench.py`, "100% vs 15.6% caller completeness", and "zero holdout leakage" `0.0297` ECE) were retracted because: (1) `frontier_hard_bench.py` used a 4-turn cap and arm-specific command coaching on deterministic outputs without exercising the decision model, (2) "100% caller completeness" was measured against stripped `rg` text matches rather than compiler-verified semantics, and (3) the 5-query Tier-1 holdout was observed across rounds before refitting calibration (`±0.02` sample noise).
>
> All primary results below (§1–§2) come from **single-shot sealed holdout evaluations** (`c2c83a2`) governed by SHA-256-frozen split manifests committed prior to tuning ([evals/docs/SPLIT.md](evals/docs/SPLIT.md), [evals/code/SPLIT.md](evals/code/SPLIT.md)) with zero post-hoc holdout tuning. Full per-dataset, per-repo, and per-task breakdowns (including every loss) are in [evals/docs/REPORT.md](evals/docs/REPORT.md) and [evals/code/REPORT.md](evals/code/REPORT.md). Earlier in-sample development runs on a 6,593-file monorepo are retained transparently in §3 as historical context, not sealed holdout generalization.

## Setup

- **Decision model:** a 12B System One decision model on one NVIDIA L40S GPU (AWS `ml.g6e.2xlarge`, estimated `$2.24/hr`), concurrency 4.
- **Zero synthetic scores:** every numeric score emitted across all evaluations has `origin: "model"`; unjudged local-only or AST-closure attachments emit `score: null`.
- **Scoped calibration:** calibration parameters are fitted strictly on Dev CV and keyed by `(protocol, model, domain)`, defaulting to identity elsewhere.

---

## 1. Track B — Documents (Sealed Holdout, Commit `c2c83a2`)

Full report: [evals/docs/REPORT.md](evals/docs/REPORT.md) · Frozen manifest: [evals/docs/SPLIT.md](evals/docs/SPLIT.md).

### 1a. Document Reranking (`grasp rerank`, 230 Official BEIR Holdout Queries / 23,000 Passages)

Every system scored the **exact same SHA-256-frozen BM25 top-100 candidate pools**, evaluated via `ir_measures`:

| Sealed Holdout Dataset | BM25 (Model-Off) | `claude-haiku-4-5` Listwise | `bge-reranker-v2-m3` (MPS) | **`grasp rerank` Final** | vs BM25 | vs BGE | Cal. ECE | Wall p50 / 100 |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| **TREC-COVID** (`test`, 50q) | `0.5768` | `0.7332` | `0.7671` | **`0.7904`** (`MRR 0.987`) | **`+21.36`** | **`+2.33`** | `0.2201`* | **`2.96 s`** |
| **ArguAna** (`test`, 60q) | `0.2745` | **`0.4131`** | `0.3703` | **`0.3593`** (`R@10 0.667`) | **`+8.48`** | `-1.10` | **`0.0333`** | **`2.83 s`** |
| **SciDocs** (`test`, 60q) | `0.1691` | `0.1729` | `0.1940` | **`0.2363`** (`MRR 0.411`) | **`+6.72`** | **`+4.23`** | **`0.0240`** | **`2.76 s`** |
| **NFCorpus** (`test`, 60q) | `0.2475` | `0.2282` | `0.2714` | **`0.3118`** (`MRR 0.505`) | **`+6.43`** | **`+4.04`** | **`0.0235`** | **`2.93 s`** |
| **Macro Avg** | **`0.3170`** | **`0.3868`** | **`0.4007`** | **`0.4244`** | **`+10.74`** | **`+2.37`** | **`0.0386`** pooled | **`2.87 s`** (`$0.0178/1k`) |

- **Model-on vs model-off ablation:** on identical frozen BM25 top-100 candidates, turning the decision model on lifts macro `nDCG@10` from **`0.3170 → 0.4244` (`+10.74` pts)** and beats BM25 on **4/4** holdout datasets — **PASS**.
- **Vs heavier baselines:** beats `BAAI/bge-reranker-v2-m3` (`+2.37` pts overall, 3/4 datasets; `-1.10` on ArguAna) and `claude-haiku-4-5` listwise (`+3.76` pts overall) — **PASS**.
- **Latency & cost:** `2.76–2.96 s` wall p50 (`2.41–2.53 s` GPU server p50) per 100 passages on 4/4 datasets at **`$0.0178 / 1k` passages** — **`34×` cheaper** (`$0.0178` vs `$0.609/1k`) and **`17×` faster** (`2.87 s` vs `43.8–55.2 s`) than LLM listwise — **PASS**.
- **\*Calibration (`systemone_12b_docs()`, Dev-CV fit only):** pooled 23,000-judgment 10-bin ECE = **`0.0386`** (`95% CI [0.0354, 0.0420]`); sparse-3 holdouts = **`0.0118`** (`95% CI [0.0100, 0.0143]`, vs `0.432` uncalibrated BGE) — **PASS (pooled)**. On dense-qrel TREC-COVID (`42.0%` positive rate vs `2.17%` Dev = `19×` prior shift), the fixed Dev-fitted intercept under-predicts (`0.2201` vs raw `0.0522`).

### 1b. Document Exploration (`grasp --only docs` vs `rg` + Read, 9 Unseen `nfcorpus/test` Queries) — MISS

Materialized into 40+ multi-section Markdown files; identical neutral prompt across both arms, `--max-turns 25`, `claude --model sonnet`, cross-family answer grading by `codex`:

| Arm | Tasks | Citation Hit | Citation Recall | Cross-Family Correctness (`codex`) | Total Billed Tokens | Cost (USD) | Mean Wall |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| `rg` + Read | 9 | `77.8%` (7/9) | `0.1561` | `11.1%` (1/9) | `3,043,950` | `$2.05` | `36.8 s` |
| **`grasp --only docs`** | 9 | `77.8%` (7/9) | `0.1365` | `11.1%` (1/9) | `3,569,957` (`+17.28%`) | `$2.16` | `42.2 s` |

- **MISS (vs `<= -30%` token target):** on a small 40-file Markdown directory with zero coaching, Claude Code ran `grasp` via Bash *alongside* native `Grep`/`Read` rather than replacing them. A user-supplied 50+ question private document benchmark is pending upload (`evals/docs/private/`).

---

## 2. Track A — Code (Sealed Holdout across `ripgrep`, `gin`, `chi`, `zod`, Commit `c2c83a2`)

Full report (including all 41 site-judgment tasks, 25 retrieval queries, and 15 E2E agent tasks): [evals/code/REPORT.md](evals/code/REPORT.md) · Frozen manifest: [evals/code/SPLIT.md](evals/code/SPLIT.md).

### 2a. Compiler-Verified Site Judgment (`41` Unseen Tasks, `1,491` Sites)

Ground truth labeled mechanically via exact `go/types` (`gin`, `chi`) and arity-mutation `cargo check` (`ripgrep`), with zero `rg` circularity:

| Arm | Tasks | Sites | TP | FP | FN | Precision | Recall | F1 | Precision Lift | p50 Wall |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| `--local-only` (Model-Off) | 41 | 1,491 | 413 | 1,078 | 0 | `27.70%` | `100.00%` | `0.4338` | — | `< 100 ms` |
| **Model-Judged `grasp` (`th=0.35`)** | **41** | **1,491** | **412** | **327** | **1** | **`55.75%`** | **`99.76%`** | **`0.7153`** | **`+28.05 pp`** | `4.60 s` |

- **Precision lift @ recall — PASS (`>= +15 pp` @ `>= 98%` R):** removes `751 / 1,078` false positives (**`-69.7%` FP**) while keeping `412 / 413` true positives (**`99.76%` recall**).
- **Overall F1 — MISS (vs `>= 0.92`):** per-repo macro F1 is `chi 0.841` (local `0.650`), `gin 0.811` (local `0.545`), and `ripgrep 0.373` (local `0.145`); `ECE = 0.1723` (`95% CI [0.157, 0.187]`). On same-package/interface collisions and receiver types declared outside the `-12/+4` line window, the 12B model chooses conservative recall over dropping real call sites.

### 2b. Unseen Semantic Retrieval & Calibration (`25` Unseen Queries, 4 Unseen Repos)

| Metric | Target | **Sealed Holdout (`c2c83a2`)** | Status |
| --- | --- | ---: | --- |
| **Must-Find Recall** | `>= 0.90` | **`1.0000`** (`25/25`) | **PASS** |
| **MRR (Rank-1 Hit Rate)** | `>= 0.93` | `0.9233` (`22/25` Rank-1) | **MISS (`-0.67 pp`)** |
| **10-bin ECE (`1,488` judgments)** | `< 0.04` | **`0.0388`** (`95% CI [0.0343, 0.0452]`, Brier `0.0150`) | **PASS** |
| **Synthetic Score Violations** | `0` | **`0`** (`origin: "model"` on all scored items) | **PASS** |
| **p50 Cold Wall Time** | — | `23.3 s` (single L40S GPU) | — |

### 2c. Fair End-to-End Agent Holdout (`15` Unseen Compiler-Verified Tasks) — PARTIAL / MIXED

Identical neutral prompt across all 3 arms (zero command coaching), `--max-turns 25`, `claude --model sonnet`, graded by `go test ./...` / `cargo test` + diff verification across `chi`, `gin`, and `ripgrep`:

| Arm | Pass Rate | Total Tokens | Token Delta | Agent Cost | Est. GPU | Total Cost | Cost Delta | Mean Turns | Mean Wall |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| `bare` (`rg` + Read) | **15/15 (`100.0%`)** | `8,969,129` | — | `$5.67` | `$0.00` | `$5.67` | — | `12.67` | `75.5 s` |
| `grasp-local` (`--local-only`) | 14/15 (`93.3%`) | **`7,627,304`** | **`-14.96%`** | **`$4.85`** | `$0.00` | **`$4.85`** | **`-14.40%`** | `12.47` | `70.9 s` |
| **Full `grasp` (recall + model)** | 14/15 (`93.3%`) | `8,263,855` | **`-7.86%`** | `$5.46` | `~$0.02` | `~$5.48` | **`-3.3%`** | **`12.00`** | **`69.9 s`** |

- Both `grasp` arms lowered tokens, cost, turns, and wall time on these 15 tasks, but missed 1 task (`chi-03-notfound`) where `bare` passed (`14/15` vs `15/15`).

### 2d. Clean-Context Unseen-Repo Agent Panel (`ripgrep`, `gin`, `zod`) — MISS

Fresh reviewers given a strictly neutral prompt (zero feature hints):
- **Mean score:** **`6.88 / 10`** (`50%` prefer first across 4 parsed reviews — misses `>= 8.5 / 10`).
- **Claude (`sonnet`) on `gin`:** `7.5 / 10` (`prefer_grasp_first: true`), docked for `18–34 s` remote cold semantic latency.
- **Codex (network-jailed `read-only` sandbox):** `7.0 / 10` (`ripgrep`, `prefer: true`), `7.0 / 10` (`gin`, `false`), `6.0 / 10` (`zod`, `false`) — praised `grasp impact --local-only`, docked because remote semantic queries failed offline and top-level `--local-only` does not yet apply to general code semantic queries.

---

## 3. Historical In-Sample Development Runs (6,593-File Monorepo)

> **Scope note:** The runs below were measured on a private 6,593-file TypeScript/TSX/Astro monorepo during earlier development rounds (not sealed holdouts). They are kept here transparently as historical Tier-1/Tier-2 reference and regression guardrails.

### 3a. Multi-File PRs (9 PRs — `bare` vs Explore Subagent vs `grasp` vs `hybrid`)

9 historical multi-file PRs replayed at the parent commit, one run per arm:

| Agent | Arm | Pass | Agent cost | Tokens | `grasp` calls | Mean wall time | 1st edit |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Claude Sonnet 5.5 | bare | 9/9 | $1.96 | 4.88M | 0 | 64.2 s | 22.8 s |
| Claude Sonnet 5.5 | subagent | 9/9 | $2.91 | 5.52M | 0 | 123.2 s | 77.7 s |
| Claude Sonnet 5.5 | **grasp** | **9/9** | **$1.66** | **4.05M** | **9** | **99.3 s** | **55.8 s** |
| Claude Sonnet 5.5 | hybrid | 9/9 | $2.76 | 6.18M | 10 | 131.5 s | 72.6 s |
| GPT-5.6-Sol (medium) | bare | 9/9 | $8.78 | 20.72M | 0 | 149.8 s | 45.6 s |
| GPT-5.6-Sol (medium) | subagent | 9/9 | $12.22 | 25.47M | 0 | 229.0 s | 118.2 s |
| GPT-5.6-Sol (medium) | **grasp** | **9/9** | **$8.01** | **17.57M** | **12** | **185.1 s** | **98.4 s** |

- Against Explore subagents, `grasp` cut agent cost by **43.0%** (Claude) and **34.5%** (Codex), tokens by **26.7%** / **31.0%**, and wall time by **23.9 s** / **43.9 s** at `9/9` pass (estimated GPU cost: `$0.20` Claude, `$0.34` Codex). Against `bare`, `grasp` cut agent cost by **15.3%** / **8.8%** and tokens by **17.0%** / **15.2%**, while remaining slower in wall time due to cold single-GPU inference.

### 3b. Smaller Models on the Same 9 PRs

| Model | Arm | Pass | Agent cost | Tokens | Mean wall time |
| --- | --- | ---: | ---: | ---: | ---: |
| Claude Haiku 4.5 | bare | 4/9 | $6.28 | 46.09M | 291.2 s |
| Claude Haiku 4.5 | **grasp** | **5/9** | $6.39 | 46.61M | 340.1 s |
| GPT-5.6-Luna (low) | bare | 8/9 | $0.77 | 11.17M | 55.6 s |
| GPT-5.6-Luna (low) | **grasp** | **9/9** | $0.78 | 11.65M | 86.7 s |

- Each smaller model gained one task (`+11.1` pts) with zero timeouts; with 9 tasks and one run per arm, one task flipping is within single-run noise, not a statistically established lift.

### 3c. Harder Cross-Package PRs (5 PRs — Non-Exhaustiveness Notice)

On 5 harder pull requests touching 3–5 packages each, adding non-exhaustiveness cues and overflow leads recovered GPT-5.6-Luna from `1/5` on pre-release `ergrep` back to `3/5` (level with `bare`), while Sonnet 5.5 scored `3/5` vs `4/5` `bare` on this single run:

| Model | Arm | Pass | Agent cost | Tokens | Mean wall time |
| --- | --- | ---: | ---: | ---: | ---: |
| GPT-5.6-Luna (low) | bare | 3/5 | $0.46 | 6.91M | 60.8 s |
| GPT-5.6-Luna (low) | **grasp** | **3/5** | $0.47 | 7.23M | 103.5 s |
| Claude Sonnet 5.5 | bare | 4/5 | $1.17 | 3.09M | 118.2 s |
| Claude Sonnet 5.5 | **grasp** | 3/5 | **$1.08** | **2.88M** | 155.5 s |

### 3d. Local Pass Timing & Tier-1 Retrieval Regression Guardrail (18 In-Sample Queries)

Walking, ignore/secret filtering, BM25, Tree-sitter declaration parsing, and the import graph across all 6,593 files took **837 ms median** (`867 ms` mean) under offline `--replay`.

| Run | Must-find recall | MRR (Rank-1) | Span recall | Requests/q | Mean wall |
| --- | ---: | ---: | ---: | ---: | ---: |
| R0 (baseline) | 0.940 | 0.903 | 0.857 | 64.7 | 51.6 s |
| R8 (pre-release) | 0.912 | 0.963 | 0.892 | 29.6 | 26.4 s |
| `v0.1.0` (`8efd744`) | 0.898 | 0.944 | 0.859 | 25.2 | 21.5 s |
| Current (`phase0-clean-all18` replay) | 0.958 | 1.000 | 0.933 | 31.7 | 29.2 s |

---

## 4. Limitations

- **Cold semantic latency:** code semantic retrieval depends on decision-model serving (`10–35 s`, `23.3 s` p50 on one L40S GPU), whereas `grasp rerank` completes 100 passages in `2.76–2.96 s` wall (`2.41–2.53 s` GPU), `--local-only` sweeps finish in `< 100 ms`, and cached repeats return in `< 0.1 s`.
- **Calibration prior shift:** calibration parameters fitted on sparse-qrel corpora (`~2.2%` positive rate) under-predict on dense-qrel corpora (`42%` positive rate like TREC-COVID); override `[profiles.<name>.calibration]` per deployment when base prevalence differs substantially.
- **No full inter-procedural typechecker:** `grasp impact`/`callers` narrows `69.7%` of false positives without a language server, but does not replace `tsc`, `gopls`, or `rust-analyzer` on same-package/interface overloads (`F1 = 0.7153`).
- **Single-run variance & cost estimates:** E2E agent suites were run once per arm, so 1-task differences sit within single-run noise; agent costs are CLI list-price estimates and GPU costs are estimated at `$2.24/hr` (`ml.g6e.2xlarge`).
