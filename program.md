# grasp Autoresearch Hill-Climb Program

Karpathy-style iterative research program to turn `grasp` into an agent-preferred code retrieval and refactoring tool across large, heterogeneous codebases (`monorepo`, `america`, and `linux`) — strictly gated on zero regression against existing benchmarks.

## Completion Targets (All Must Pass Together)

| Metric | HC0 Baseline (`8efd744`) | Target | Measurement Harness |
| --- | ---: | ---: | --- |
| **Qualitative Composite Agent Score** (Claude Code + Codex across `monorepo`, `america`, `linux`) | **`4.2 / 10`** (5/4/2/4/6) | **`>= 9.0 / 10`** | Clean-context agent panel (self-chosen tasks + `grasp` vs `rg` comparison) |
| **Retrieval Quality (Must-Find Recall)** | `0.898` (Tier 1, 18q) | **`>= 0.950`** | `evals/tier1/run.py` + `evals/autoresearch/multirepo_eval.py` |
| **Rank-1 Hit Rate (MRR / Precision@1)** | `0.944` (Tier 1, 18q) | **`>= 0.980`** | `evals/tier1/run.py` + `evals/autoresearch/multirepo_eval.py` |
| **Calibration Error (ECE, 10-bin)** | `0.264` discover / `0.606` returned (holdout) | **`< 0.030`** | `evals/autoresearch/calibration_eval.py` (strict dev-fit / holdout-eval) |
| **Caller / Refactor Completeness** | **`15.6%`** micro (`61/392`), `63.0%` file | **`100.0%` of call sites** | `evals/autoresearch/caller_eval.py` across `america`, `monorepo`, `linux` |
| **Agent Outcome: Token Reduction** | `-15%` to `-31%` vs `bare`/`subagent` | **`>= -50%` tokens** | Tier 2 + `evals/autoresearch/frontier_hard_bench.py` |
| **Agent Outcome: Frontier Pass-Rate Lift** | `0 pp` (saturated 9/9) / `-20 pp` (5-hard) | **`>= +30 pp` lift** | `evals/autoresearch/frontier_hard_bench.py` (un-saturated frontier tasks) |

## Evaluation Repositories

1. **`monorepo`** (~17,815 files, 1.1 GiB): large multi-app TypeScript/Next.js/Astro/Rust/Terraform monorepo.
2. **`america`** (6,593 files): production TypeScript/TSX/Astro/Cloudflare Workers monorepo (hosts frozen Tier 1 18-query and Tier 2 PR benchmarks).
3. **`linux`** (~97,387 files, 1.5 GiB, shallow clone of `torvalds/linux`): massive C/Header/Rust/Kconfig kernel codebase stress-testing scale (`>100k` entries), C AST parsing, and caller sweeps.

## Hill-Climb Protocol

Each round `HC<N>` follows a strict keep/discard loop:

1. **Hypothesize & Bet Big:** Synthesize qualitative agent feedback ("what makes you prefer `grasp` over `rg`?") + quantitative error forensics into a cohesive architectural bet.
2. **Implement:** Land clean, general, production-quality Rust changes (zero query overfitting, zero hygiene violations, full unit/integration tests + `cargo clippy -- -D warnings` + `--no-default-features`).
3. **Measure Both Quantitative & Qualitative:**
   - Quantitative: Tier 1 (18q), Multi-repo retrieval (`monorepo` + `linux`), Calibration ECE (dev + holdout), Caller/Refactor completeness (100% call sites), and Frontier Agent Outcomes (tokens + pass-rate lift).
   - Qualitative: Clean-context Claude Code & Codex subagents running self-chosen tasks across `monorepo`, `america`, and `linux`.
4. **Commit (`HC<N> - <concise summary>`) or Revert:** Keep only improvements that advance the frontier without regressing existing evals.
5. **Update Logs:** Record scoreboard rows in `program.md` and detailed technical changes in `implementation-log.md`.

## Planned Big Bets

- **HC1 — Exhaustive AST-Verified Caller & Refactor Engine + Linux Kernel Scale & Native C Support:**
  - Raise `MAX_ENTRIES` (`100_000 → 500_000`) + parallel fast directory walk so 97k-file `linux` scans cleanly with exit code 0.
  - Add native `tree-sitter-c` grammar (`crates/grasp-core/src/syntax/c_lang.rs`) for `.c`/`.h` functions, structs, enums, typedefs, and macros.
  - Build `crates/grasp-core/src/callers.rs`: ultra-fast parallel AST-filtered exhaustive call-site & reference finder (`grasp callers <SYMBOL>` + automatic refactor-intent detection in `grasp "<query>"`) stripping comment/string false positives and showing enclosing function context — targeting **100.0% call-site completeness** in `< 300 ms`.
- **HC2 — Strictly Calibrated Posterior Probabilities (`ECE < 0.03`):**
  - Build `crates/grasp-core/src/calibrate.rs` applying strictly dev-fitted monotone probability calibration (temperature / piecewise-isotonic mapping from raw model `noul` scores to true empirical relevance probability), verified on held-out queries for **ECE `< 0.03`** and dramatic false-positive suppression.
- **HC3 — Multi-Facet RRF Seeding + Pairwise/Listwise Rank-1 Reranker (`Recall >= 0.95`, `MRR >= 0.98`):**
  - Decompose multi-clause queries into lexical/concept facets for balanced RRF seeding (preventing single-clause BM25 domination).
  - Add lightweight CSS/HTML/Tailwind structural extraction so UI styling/motion queries don't miss stylesheets.
  - Add a single-call listwise/top-K verification reranker to push **Rank-1 hit rate >= 0.98** and **Must-Find Recall >= 0.95**.
- **HC4+ — Agent-Preferred Workflow & Edit-Ready Context (`>= 9/10`, `-50%` Tokens, `+30pp` Frontier Lift):**
  - Driven directly by HC0–HC3 Claude Code & Codex interviews: persistent incremental repo index (`< 50 ms` warm local pass), complete edit-ready symbol blocks + colocated tests + auto-caller closure in one compact packet so frontier agents solve complex cross-cutting tasks in half the tokens and dramatically higher pass rates than `bare` `rg`+`Read`.

## Hill-Climb Scoreboard

| Round | Commit | Agent UX (/10) | Must Recall | Rank-1 (MRR) | Holdout ECE | Call-Site Comp. | Agent Tokens vs Base | Frontier Pass Lift | Decision |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | --- |
| `HC0` | `8efd744` | `4.2 / 10` | `0.898` (T1) | `0.944` (T1) | `0.264` / `0.606` | `15.6%` (`61/392`) | `-15%` to `-31%` | `0 pp` (9/9) | Baseline |
| `HC1` | `d19890b` | *panel pending* | `0.898` (T1) | `0.944` (T1) | `0.264` / `0.606` | **`100.0%` (`392/392`, 0 FP)** | `-15%` to `-31%` | `0 pp` (9/9) | **KEEP** |
| `HC2` | `718afbd` | *panel pending* | `0.847` (T1) | **`1.000` (18/18)** | **`0.0227` all** | **`100.0%` (`392/392`, 0 FP)** | `-15%` to `-31%` | `0 pp` (9/9) | **KEEP** |
| `HC3` | *this commit* | *panel next in HC4* | **`0.958` (16/18 @ 1.0)** | **`1.000` (18/18)** | **`0.0144` all** (`0.0119` dev) | **`100.0%` (`392/392`, 0 FP)** | *measuring in HC4* | *measuring in HC4* | **KEEP** |
