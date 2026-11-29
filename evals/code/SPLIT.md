# Track A — Code Recall + Model-Judged Precision Frozen Split Manifest

Frozen BEFORE any prompt, batching, or calibration tuning.

## 1. Pinned Unseen OSS Holdout Repositories

| Repo | Language | Pinned Commit SHA | Tracked Files |
| --- | --- | --- | ---: |
| `BurntSushi/ripgrep` | Rust | `3e85c6c148fdce38a99ceeb9d2780dc7b03b4a4f` | 231 |
| `gin-gonic/gin` | Go | `eb4d4b52e5a0cf794e915ac2a62f0b0e3c631fa8` | 130 |
| `go-chi/chi` | Go | `c64ed7d6635f33a8b2feaff7dcfa55677023ac7d` | 111 |
| `colinhacks/zod` | TypeScript | `d40c329910436e528d3c26cb1b9179e05abebf05` | 746 |

## 2. Compiler-Verified Site-Judgment Benchmarks (Arity-Mutation Compiler Oracle — Zero `rg` Circularity)

Ground truth is constructed mechanically by injecting a required sentinel parameter into ONLY the target function definition in an ephemeral repo copy and running the real language compiler (`cargo check --workspace --all-targets`, `go build ./...` + `go test -run=^$ ./...`). Every non-import candidate site harvested by `grasp callers --local-only` is labeled `1` iff the compiler reports an arity/type mismatch at that site, and `0` otherwise.

| Split | File | Repos | Tasks | Candidate Sites | Positives | Negatives | `--local-only` Precision | SHA-256 |
| --- | --- | --- | ---: | ---: | ---: | ---: | ---: | --- |
| **Dev (tune freely)** | `evals/code/dev_site_judge.json` | `egrep` (Rust) | 18 | 333 | 197 | 136 | `59.16%` | `d744d6298506b6d8` |
| **Sealed Holdout (Baseline + Final ONLY)** | `evals/code/holdout_site_judge.json` | `ripgrep`, `gin`, `chi` | 42 | 1,501 | 142 | 1,359 | `9.46%` | `bc7f81ad8a01f2d3` |

## 3. Unseen Semantic Retrieval & Calibration Holdout

- **Dev (tune freely):** existing `america` dev-13 retrieval queries (and Tier 1 18-query replay non-regression check).
- **Sealed Holdout (`evals/code/holdout_retrieval.json` (SHA-256 `b7dbb9d9d205ecd7`)):** 25 unseen behavioral retrieval queries spanning `ripgrep`, `gin`, `chi`, and `zod` with verified gold files (`>= 500` model judgments), scored ONLY at Baseline and Final with 95% bootstrap confidence intervals.

## 4. Fair End-to-End Agent Eval (`evals/code/holdout_agent.json`)

- 15 unseen compiler-verified refactor/bug-fix tasks across `ripgrep`, `gin`, `chi`, and `zod`.
- **Identical neutral prompt** across `bare` (`rg` + Read), `grasp --local-only`, and full `grasp` (recall + model judgment). Zero arm-specific command coaching.
- **Identical generous turn budget:** `--max-turns 25`.
- `SKILL.md` contains zero benchmark repo or symbol names (enforced by CI anti-overfitting gate).
- Graded automatically by running real test suites (`cargo test`, `go test ./...`) + compiler checks, reporting pass rate, total billed tokens, wall time, and total cost (agent + model GPU).

## 5. Holdout Integrity Policy

- Holdouts are scored ONLY at Round 0 Baseline and the single Final evaluation. Never inspect holdout errors or use holdout metrics to keep/revert commits or refit calibration.
- Any accidental intermediate holdout access must be logged in `evals/code/LOG.md` and discarded.
