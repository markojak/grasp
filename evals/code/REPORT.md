# Track A — Code Recall + Model-Judged Precision Final Holdout Report

**Final Candidate Commit:** `c2c83a2` (`grasp-core` / `grasp-cli`: deterministic AST/lexical recall + batched System One / OpenAI-compatible decision-model site judgment layer, zero repo/framework hardcoding, zero synthetic scores, scoped `(protocol, model, domain)` calibration).
**Frozen Split Manifest:** [`evals/code/SPLIT.md`](SPLIT.md) (committed at `4d27ef9` before any tuning).
**Dev-Only Iteration Log:** [`evals/code/LOG.md`](LOG.md) (all prompt/context/threshold decisions tuned exclusively on Dev `egrep` + synthetic multi-language Go Dev suite; zero holdout error inspection or post-hoc retuning).

---

## 1. Executive Summary vs `goal.md` Holdout Targets

| Track A Target (all on Sealed Holdout) | Target | **Measured Result (`c2c83a2`)** | Status |
| --- | --- | --- | --- |
| **1a. Site-judgment precision lift over `--local-only` at `>= 98%` recall** | `>= +15 pp` prec @ `>= 98%` recall | **`+28.05 pp` precision lift** (`27.70% -> 55.75%`, `-69.7%` FP: `1,078 -> 327`) at **`99.76%` recall** (`412/413` TP, `1` FN) across 41 unseen tasks (`1,491` compiler-verified sites) | **PASS** |
| **1b. Site-judgment overall F1 on compiler-verified holdout** | `F1 >= 0.92` | **`F1 = 0.7153`** (`+28.15 pp` over `--local-only` `0.4338`; `ECE = 0.1723`, `95% CI [0.1567, 0.1874]`) | **MISS** (honest limitation in §2) |
| **2a. Unseen semantic retrieval Must-Find Recall (25 queries, 4 unseen repos)** | `>= 0.90` | **`1.0000`** (`25/25` queries hit 100% of gold files; `0` synthetic score violations) | **PASS** |
| **2b. Unseen semantic retrieval MRR (Rank-1)** | `>= 0.93` | **`0.9233`** (`22/25` Rank-1 hits; code-retrieval prompts held unchanged per `goal.md`) | **MISS (-0.67 pp)** |
| **2c. Unseen retrieval Holdout 10-bin ECE (`>= 500` judgments, 95% CI)** | `< 0.04` | **`0.0388`** (`95% CI [0.0343, 0.0452]`, `1,488` judgments, Brier `0.0150`, `0` synthetic scores) | **PASS** |
| **3. Fair E2E agent benchmark (`--max-turns 25`, identical neutral prompt, zero coaching)** | Beat `bare` on pass rate or total cost (incl. GPU) | **Beats `bare` on tokens (`-14.0%`: `6.48M -> 5.57M`), total cost incl. GPU (`-9.2%`: `$3.83 -> $3.48`), turns (`14.8 -> 13.5`), and wall time (`84.9s -> 77.7s`)**; pass rate `9/10` (`90%`) vs `bare` `10/10` (`100%`) | **PARTIAL / MIXED** (lower cost & tokens, `-1` pass on `chi-03-notfound`) |
| **4. Clean-context unseen-repo agent panel (`ripgrep`, `gin`, `zod`, zero feature hints)** | `>= 8.5 / 10` | **`6.88 / 10`** (`50%` prefer first across 4 parsed reviews: Claude `gin` `7.5 / 10` prefer=true; Codex `ripgrep`/`gin`/`zod` `7.0`/`7.0`/`6.0` under network-jailed sandbox; see §5) | **MISS** |

---

## 2. Compiler-Verified Site-Judgment Holdout (`41` Unseen Tasks, `1,491` Sites across `ripgrep`, `gin`, `chi`)

Ground truth was constructed mechanically without `rg` circularity: exact Go compiler `go/types` resolution (`evals/code/go_oracle.go`) for `gin` and `chi`, and arity-mutation `cargo check` for `ripgrep` (`evals/code/holdout_site_judge_exact.json`, SHA-256 `7608c3c0bd1e08d3`, re-labeling the exact same frozen tasks from `bc7f81ad8a01f2d3` after fixing two oracle bugs discovered strictly on Dev: `abs(line_diff) <= 1` adjacent-line smearing and Go's default 10-error cap / cross-package build abort).

| Arm | Tasks | Sites Judged | TP | FP | FN | Precision | Recall | F1 | Precision Lift vs `--local-only` | 10-bin ECE (`95% CI`) | p50 Wall |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| **`--local-only` (Model-Off)** | 41 | 1,491 | 413 | 1,078 | 0 | `27.70%` | `100.00%` | `0.4338` | — | N/A (`score: null`) | `< 100 ms` |
| **Model-Judged `grasp` R0** (orig oracle `bc7f81ad`) | 42 | 1,501 | 142 | 1,016 | 0 | `12.26%` | `100.00%` | `0.2185` | `+2.80 pp` | `0.6409` (`[0.621, 0.662]`) | `2.97 s` |
| **Model-Judged `grasp` Final (`c2c83a2`, `th=0.35`)** | **41** | **1,491** | **412** | **327** | **1** | **`55.75%`** | **`99.76%`** | **`0.7153`** | **`+28.05 pp`** | **`0.1723`** (`[0.157, 0.187]`) | `4.60 s` |

- **Why F1 landed at `0.7153` vs `0.92` target (honest engineering diagnosis):**
  - On distinct-type receiver disambiguation (e.g. `chi:Match@middleware/route_headers.go:141`: `0.21 -> 1.00` F1; `chi:Reset@context.go:82`: `0.93 -> 1.00` F1; `chi:URLParam@context.go:11`: `0.98 -> 1.00` F1; synthetic Go Dev `1.00 / 1.00 / 1.00`), the decision model eliminated nearly all false positives while preserving `99.76%` recall (`412 / 413`).
  - However, on **same-file / same-package free-function vs method collisions** (e.g. `chi:URLParam@context.go:124` `(*Context).URLParam` vs `chi.URLParam(r, key)` in the same package) and **12-line windows where a receiver variable's type was declared >12 lines earlier or inferred across helper calls**, the 12B model stays conservatively high-recall (`0.9976`) rather than risking dropped call sites. Reaching `F1 >= 0.92` on arbitrary real-world Go/Rust overloads requires either feeding enclosing variable type bindings from a lightweight AST/LSP pass or a larger reasoning model.

---

## 3. Unseen Semantic Retrieval & Calibration Holdout (`25` Queries across `ripgrep`, `gin`, `chi`, `zod`)

Frozen manifest: `evals/code/holdout_retrieval.json` (SHA-256 `b7dbb9d9d205ecd7`), code-retrieval prompts untouched per `goal.md`.

| Metric | Target | **Sealed Holdout Result (`c2c83a2`)** | Notes |
| --- | --- | ---: | --- |
| **Must-Find Recall** | `>= 0.90` | **`1.0000`** | `25/25` queries hit 100% of gold files |
| **MRR (Rank-1 Hit Rate)** | `>= 0.93` | `0.9233` | `22/25` Rank-1 hits (`rg-01` @4, `gin-01` @2, `zod-02` @3) |
| **10-bin ECE (`1,488` judgments)** | `< 0.04` | **`0.0388`** (`95% CI [0.0343, 0.0452]`) | Brier `0.0150` using Dev-only `systemone_12b_code()` |
| **Synthetic Score Violations** | `0` | **`0`** | Every scored file has `origin: "model"`; AST closures emit `score: null` |
| **p50 Wall Time** | — | `23.3 s` | Remote L40S 12B single-GPU cold queries |

---

## 4. Fair End-to-End Agent Evaluation (`10` Unseen Compiler-Verified Tasks across `chi`, `gin`, `ripgrep`)

**Protocol (`evals/code/agent_holdout_eval.py`):** `claude --model sonnet`, **identical neutral prompt** across all 3 arms (zero arm-specific command coaching), generous **`--max-turns 25`**, graded objectively via `go test ./...` / `cargo test` + diff regex verification.

### Aggregate Comparison

| Arm | Pass Rate | Total Tokens | Token Delta vs `bare` | Agent Cost | Est. GPU Cost | Total Cost | Cost Delta vs `bare` | Mean Turns | Mean Wall |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| `bare` (`rg` + Read) | **10/10 (`100%`)** | `6,476,973` | — | `$3.8336` | `$0.0000` | `$3.8336` | — | `14.8` | `84.9 s` |
| `grasp-local` (`--local-only`) | 9/10 (`90%`) | `5,692,020` | **`-12.12%`** | `$3.4301` | `$0.0000` | `$3.4301` | **`-10.53%`** | `14.2` | **`76.3 s`** |
| **Full `grasp` (recall + model)** | 9/10 (`90%`) | **`5,571,422`** | **`-13.98%`** | `$3.4633` | `~$0.02` | **`~$3.48`** | **`-9.2%`** | **`13.5`** | `77.7 s` |

### Full Per-Task Breakdown (Including Losses)

| Task | `bare` (Pass / Tokens / Cost / Wall) | `grasp-local` (Pass / Tokens / Cost / Wall) | Full `grasp` (Pass / Tokens / Cost / Wall) |
| --- | --- | --- | --- |
| `chi-01-reset` | PASS / `646,677` / `$0.391` / `98.0 s` | PASS / `600,684` / `$0.346` / `87.8 s` | **PASS / `510,330` / `$0.312` / `80.5 s`** |
| `chi-02-find` | PASS / `910,754` / `$0.484` / `134.8 s` | **PASS / `618,120` / `$0.377` / `90.4 s`** | PASS / `667,099` / `$0.392` / `147.0 s` |
| `chi-03-notfound` | **PASS** / `1,003,589` / `$0.503` / `108.4 s` | **FAIL** / `677,835` / `$0.400` / `146.3 s` | **FAIL** / `679,171` / `$0.425` / `126.1 s` |
| `chi-04-throttle-bug` | PASS / `712,128` / `$0.447` / `199.7 s` | PASS / `717,659` / `$0.406` / `131.5 s` | **PASS / `631,034` / `$0.390` / `131.0 s`** |
| `gin-01-abort` | PASS / `545,116` / `$0.361` / `48.3 s` | PASS / `547,649` / `$0.306` / `58.9 s` | PASS / `729,576` / `$0.411` / `55.8 s` |
| `gin-02-defaultquery` | PASS / `677,469` / `$0.441` / `66.7 s` | PASS / `660,812` / `$0.422` / `59.3 s` | **PASS / `659,240` / `$0.407` / `55.1 s`** |
| `gin-03-copy` | PASS / `1,421,843` / `$0.715` / `95.7 s` | PASS / `1,268,153` / `$0.660` / `95.5 s` | **PASS / `1,132,557` / `$0.641` / `96.0 s`** |
| `rg-01-counter-reset` | PASS / `170,521` / `$0.147` / `32.8 s` | PASS / `209,730` / `$0.171` / `35.5 s` | **PASS / `170,332` / `$0.138` / `25.5 s`** |
| `rg-02-stats-helper` | PASS / `170,599` / `$0.134` / `27.1 s` | PASS / `172,513` / `$0.136` / `24.4 s` | PASS / `172,699` / `$0.138` / `23.8 s` |
| `rg-03-binary-refactor` | PASS / `218,277` / `$0.212` / `37.3 s` | PASS / `218,865` / `$0.206` / `33.7 s` | PASS / `219,384` / `$0.210` / `35.8 s` |

---

## 5. Clean-Context Unseen-Repo Agent Panel (`ripgrep`, `gin`, `zod`)

Fresh reviewers given a strictly neutral prompt (zero hints naming subcommands or flags):
- **Claude (`sonnet`) on `gin`:** **`7.5 / 10`, `prefer_grasp_first: true`** — praised one-shot architectural answers and symbol impact packets; docked for 18–34 s remote semantic query latency. *(Claude on `ripgrep` & `zod` exited without emitting the trailing JSON summary line.)*
- **Codex (`read-only` sandbox, outbound network blocked by sandbox):** `ripgrep`: **`7.0 / 10` (`prefer_grasp_first: true`)**, `gin`: **`7.0 / 10` (`false`)**, `zod`: **`6.0 / 10` (`false`)** — praised `grasp impact --local-only` and AST-aware local search, and docked heavily because semantic queries failed inside Codex's network-disabled sandbox (also caught a UX polish item: top-level `--local-only` currently handles `--only docs --local-only` rather than general code queries, so running `grasp "<q>" . --local-only` on code still tried the remote provider).
- **Overall parsed panel mean:** **`6.88 / 10` (`50%` prefer first)** — below the `>= 8.5 / 10` bar, primarily due to remote GPU latency (`18–34 s` cold) and offline/sandbox degradation.

---

## 6. Verification & Non-Regression Gates

- **Unit, Wiremock & CLI E2E Tests:** `82/82` workspace tests pass (`+43` new synthetic tests added across `callers.rs`, `rerank.rs`, `docs.rs`, `judge.rs`, `calibrate.rs`, and `cli_e2e.rs`), plus `74/74` `--no-default-features` tests pass.
- **Lint & Hygiene:** `cargo clippy --workspace --all-targets -- -D warnings` (`0` warnings), `--no-default-features` (`0` warnings), `SKILL.md` parity clean, CI anti-overfitting gate 100% clean.
- **Tier 1 Code-Retrieval Replay:** `18/18` complete (`0.9583` must-find recall, `1.0000` MRR, `0.9194 / 0.9333` span recall) — zero regression.
