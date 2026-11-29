# grasp — Unified General-Purpose Retrieval, Reranking & Judgment Goal

Make `grasp` a general-purpose retrieval, reranking, and semantic-judgment CLI/library built with the **decision model at the center**, proven independently across **code** and **documents** on freshly frozen, zero-leakage holdouts with zero benchmark overfitting or rigged evaluations.

---

## Core Architecture (Shared Across Code & Documents)

Both code and document workflows share the same two-stage contract powered by any **System One** or **OpenAI-compatible** decision model:

1. **Deterministic local pass = complete recall (0 model calls).**
   - **Code:** language-agnostic lexical/AST harvesting via Tree-sitter (`TS/JS/Rust/Python/Go/Astro/C`) and BM25 + import expansion for call sites, enclosing blocks, guards, string literals, exports, and definitions.
   - **Documents:** heading-aware section chunking (`md`, `mdx`, `rst`, `txt`, `adoc`, `html`) + BM25 lexical recall.
   - **Rerank (`grasp rerank`):** caller-supplied query and candidate passages as JSONL (`stdin` or `--input`).
2. **Decision model = semantic precision & calibrated ranking.**
   - Batch harvested or supplied items into KV-cached requests within the model's context budget (e.g., `8,192` tokens for Erica), explicitly naming each candidate in its question (`state.items[i]`).
   - Use **domain-specific decision prompts** — never leak the code rubric into documents or alter existing code-retrieval prompts without proving zero regression:
     - **Code retrieval:** existing behavioral code-discovery rubric (Tier 1 / Tier 2 preserved).
     - **Code site judgment:** fuzzy yes/no judgments for `grasp impact` / `grasp callers` (refactor relevance, guard validity, live dynamic string binding, dead-code reachability).
     - **Document retrieval & reranking:** document-specific prompts (*"does this passage answer / support the query?"*).
3. **Explicit `--local-only` / `--no-model` boundary:** when run without a decision model, output must explicitly declare itself as unjudged syntactic/lexical recall with `score: null`.

---

## Capabilities to Ship

### Track A — Code: Deterministic Recall + Decision-Model Precision
1. **Model-judged `grasp impact` & `grasp callers`:**
   - Local engine harvests 100% of syntactic candidates; batched decision-model calls judge the fuzzy semantic calls regexes get wrong:
     - *Refactor impact:* does this site belong to the target symbol and actually require review/change (vs same-name shadows, property keys, mocks, unrelated re-exports)?
     - *Guard & reachability:* is this call site actually gated/enabled by the reported condition (nested control flow, early returns, helper-delegated guards, inversions)?
     - *Dynamic bindings:* is this string literal a live runtime contract/hook binding (vs log text, error copy, or test title)?
     - *Dead code:* is this wrapper/symbol genuinely unused vs dynamically, reflectively, or table-wired?
   - Default mode runs recall → model judgment; `--local-only` runs recall only and labels every site `judged: false`.

### Track B — Documents: General Reranker & Document Explorer
1. **`grasp rerank`:**
   - Reads a query and candidate passages as JSONL from `stdin` or `--input`.
   - Prints each candidate's `id`, calibrated `score`, and `rank` in both `text` and `--format json`.
   - Packs candidates into batched requests naming each passage (`state.items[i]`) within the model's token budget (`8,192` for Erica).
2. **Document exploration (`grasp "<question>" <dir> --only docs`):**
   - Returns ranked passages from `md`, `mdx`, `rst`, `txt`, `adoc`, and `html` files.
   - Chunks at document headings rather than fixed line windows, emitting verbatim excerpts with section heading context and exact line ranges.

---

## Non-Negotiable Integrity & Anti-Cheating Rules

1. **Decision model at the center — mandatory ablations everywhere.**
   - Every reported gain across BOTH Track A and Track B must include an explicit ablation on identical candidates: **model off** (BM25 / lexical / AST heuristics only) vs **model on**.
   - Only the model-on minus model-off delta counts as a decision-model win. Report candidate-generation gains separately.
2. **No fabricated scores.**
   - Every numeric `score` in any text or JSON output must come directly from the decision model.
   - Heuristic attachments (e.g., AST definition closure, `--local-only` sites) must emit `score: null` and an explicit provenance tag (e.g., `origin: "ast_closure"` or `"local_only"`), never a synthetic constant passed through a calibrator.
3. **Scoped calibration only.**
   - Fit and store calibration parameters keyed strictly by `(protocol, model, domain)` (e.g. `(systemone, erica-12b, code)` vs `(systemone, erica-12b, docs)`), or from explicit profile config.
   - Default to `BetaCalibrator::identity()` for any uncalibrated provider, model, or domain. Never apply code calibration to documents, or one model's calibration to another model.
4. **Zero repo-, dataset-, corpus-, or framework-specific code in `crates/`.**
   - Keep `crates/` strictly provider-neutral and domain-general (per `AGENTS.md`).
   - Enforce an automated CI/test anti-overfitting gate that fails if any benchmark repo paths, framework/corpus hacks (`wrangler`, `turnstile`, `lsm_hook_defs`, `bpf_lsm`, `prog_tests`, `skel.h`), BEIR dataset names, or benchmark symbol names appear anywhere under `crates/`.
5. **Strict sealed holdout discipline.**
   - Both holdout manifests (`evals/code/SPLIT.md` and `evals/docs/SPLIT.md`) must be written with pinned commit hashes / dataset versions / SHA-256 manifests and **committed BEFORE any tuning begins**.
   - Holdouts may be scored **ONLY twice**: at Baseline (Round 0) and at the single final evaluation.
   - Never inspect holdout errors, never accept/revert commits using holdout metrics, and never refit calibration after seeing holdout ECE. Any accidental intermediate holdout look must be recorded in the log and that result discarded.
6. **Fair end-to-end agent evaluation protocol (both tracks).**
   - `rg` + Read, `grasp --local-only`, and full `grasp` receive **identical neutral task prompts** — zero arm-specific command coaching (never tell an arm which exact subcommand to run or to skip follow-up reads).
   - **Identical, realistic turn budget (`>= 20–25` turns)** across every arm (never a 4-turn cap).
   - `SKILL.md` must contain **zero** benchmark repo names, corpus names, or benchmark symbols.
   - Report full per-task results including losses, total agent tokens, total wall time, and **total cost (agent + decision model GPU/API)** alongside 95% bootstrap confidence intervals where sample size permits.
7. **No regression on existing code retrieval.**
   - Do not alter the code-retrieval prompts or regress Tier 1 / Tier 2 code retrieval; rerun Tier 1 `--replay` every round to prove zero regression.
8. **Real test coverage every round.**
   - Add `>= 40` synthetic unit and wiremock integration tests covering `callers.rs`, the model-judged site pipeline, the document heading chunker, the `grasp rerank` batch builder, provenance/calibration invariants, and an end-to-end CLI test per new command.
   - Every round must pass `cargo test --workspace`, `cargo test -p grasp-core --no-default-features`, `cargo clippy --workspace --all-targets -- -D warnings`, anti-overfitting gate, `SKILL.md` parity, and Tier 1 replay.

---

## Phase 0 — Cleanup & Honesty Reset (Must Finish Before Any Tuning)

1. Remove all repo/benchmark hardcoding from `crates/grasp-core/` (`kernel/bpf/bpf_lsm.c:24,33`, `include/linux/lsm_hook_defs.h`, `LSM_HOOK_INIT`, `prog_tests/`, `.skel.h`, `turnstile`, `metadata?.turnstile`, and `wrangler.*` reserved slots in `hybrid.rs`) and add the automated anti-overfitting CI check.
2. Delete synthetic `raw_score: 0.91` in `retrieve.rs:2437-2443` and refactor `BetaCalibrator` to `(protocol, model, domain)` keyed lookup defaulting to identity.
3. Retract overstated `v0.2.0` claims in `README.md`, `BENCHMARKS.md`, and `assets/` (do not claim holdout-unverified or coached-benchmark numbers).
4. Land the shared batched item-judgment primitive (`state.items[i]`) and the synthetic unit + wiremock test suite.
5. Verify clean baseline Tier 1 replay and all workspace CI gates.

---

## Phase 1 — Frozen Benchmarks & Splits (Commit Before Any Tuning)

### Track A — Code (`evals/code/SPLIT.md`)
- **Dev (tune freely):** existing `america` dev-13 retrieval queries + dev refactor/judgment symbols on `egrep` and dev repos.
- **Sealed Holdout (Baseline + Final ONLY):**
  - **>= 3 brand-new unseen OSS repositories** across distinct languages (TypeScript, Rust, Go/Python/C) pinned at immutable commits never touched during development.
  - **Site Judgment Eval (`>= 30` unseen tasks, `>= 500` candidate sites):** ground truth verified via compiler/typechecker (`tsc`, `cargo check`, `go build`, compiler diagnostics) or line-verified semantics — **never** `rg` text matches. Compares `--local-only` vs full `grasp` (recall + model judgment).
  - **End-to-End Agent Eval (`>= 15` unseen real bug-fix/refactor PRs or compiler-verified change tasks):** identical neutral prompt, `>= 25` turn budget, comparing `bare` (`rg` + Read), `grasp --local-only`, and full `grasp`.
  - **Code Calibration Eval (`>= 25` unseen queries / `>= 500` model judgments):** calibration fitted strictly via Dev-only CV; holdout 10-bin ECE and Brier reported with 95% bootstrap CI.

### Track B — Documents (`evals/docs/SPLIT.md`)
- **Dev (tune freely):** BEIR **SciFact** (train/dev), **FiQA-2018** (dev), **NFCorpus** (dev).
- **Sealed Holdout (Baseline + Final ONLY):** BEIR **TREC-COVID**, **ArguAna**, **SciDocs**, **NFCorpus** (test), plus **1 private document set of 50+ questions with gold passages supplied by the user**.
- **Rerank protocol:** BM25 top-100 → rerank → `nDCG@10`, `Recall@10`, `MRR@10` computed via `ir_measures` or `pytrec_eval`. Report **every dataset individually**, not just averages.
- **Baselines (same harness, identical BM25 top-100 candidates):**
  1. `BM25` (model-off ablation)
  2. `bge-reranker-v2-m3` (cross-encoder)
  3. An LLM listwise reranker of comparable cost
- **Document Exploration protocol:** agent answers document questions using `rg` + Read vs `grasp "<question>" <dir> --only docs` with identical neutral instructions, turn budget `>= 20`, and zero command coaching. Graded on **gold-passage citation recall**, **answer correctness (judged by a different model family)**, and **total tokens & cost**.

---

## Phase 2 — Concurrent Dev-Only Hill Climbs (Up to 15 Rounds per Track)

Run both tracks concurrently against their respective **Dev** splits, keeping or reverting each round strictly on Dev metrics + shared non-regression checks:

- **Track A log:** `evals/code/LOG.md` (every round, including reverted/failed attempts)
- **Track B log:** `evals/docs/LOG.md` (every round, including reverted/failed attempts)
- **Shared changes:** whenever shared batching, transport, caching, or calibration code changes, verify **both** Track A Dev and Track B Dev plus Tier 1 code replay before keeping the commit.

---

## Phase 3 — Single-Shot Sealed Holdout Targets & Stop Criteria

Stop each track when **all of its holdout targets pass** or after **15 rounds**, whichever comes first. Run each sealed holdout **once** at the end (no post-hoc tuning on holdout misses).

### Track A — Code Holdout Targets
1. **Model-judged site precision:** F1 `>= 0.92` and strictly beats `--local-only` by **`>= +15 pp` precision** at `>= 98%` recall on compiler-verified ground truth.
2. **Unseen semantic retrieval & calibration:** Must-Find Recall `>= 0.90`, MRR `>= 0.93`, 10-bin Holdout ECE `< 0.04` (with 95% bootstrap CI; zero synthetic scores).
3. **Fair end-to-end agent benchmark (`>= 25` turns, identical prompt):** full `grasp` beats `bare` on pass rate or total cost (including model cost) with zero coaching tricks.
4. **Clean-context agent panel (unseen OSS repos, zero feature-hinting prompts):** honest preference for `grasp` and composite score `>= 8.5/10` across Claude Code and Codex.

### Track B — Document Holdout Targets
1. **Rerank lift over BM25:** `nDCG@10 >= BM25 + 8` points on average across holdout datasets, **and strictly above BM25 on every single holdout dataset**.
2. **Cross-encoder parity:** `nDCG@10` within **2 points** of `bge-reranker-v2-m3`, or better (and compared transparently against the similar-cost LLM listwise reranker).
3. **Document calibration:** 10-bin ECE **`< 0.05`** on holdout using the `(model, docs)` calibration parameters.
4. **Rerank latency & cost:** 100 passages in **`<= 3.0 s` p50** on the reference GPU; report cost per 1k passages.
5. **Document exploration:** **`>= 30%` fewer tokens** than `rg` + Read at equal or better gold-passage citation recall and cross-family judged answer correctness.

---

## Required Final Deliverables

Regardless of whether every target passes or the 15-round cap is reached, finish with:
- `evals/code/REPORT.md` — full holdout table (per repo & per task), `--local-only` vs model-on ablation, calibration CIs, fair agent results (including losses), limitations, and what failed.
- `evals/docs/REPORT.md` — per-dataset holdout table (`TREC-COVID`, `ArguAna`, `SciDocs`, `NFCorpus test`, private 50+ Q set), model-on/off ablation, `BM25` / `bge-reranker-v2-m3` / LLM-listwise baselines, latency & cost per 1k passages, exploration token/citation/correctness table, limitations, and what failed.
- Update `README.md`, `BENCHMARKS.md`, and `assets/` **only after** both reports are finalized, citing strictly verified holdout results.
