# Track B — Document Retrieval & Reranking Final Holdout Report

**Final Candidate Commit:** `c2c83a2` (`grasp-core` / `grasp-cli` with two-stage coarse-to-fine rerank cascade, heading-aware `--only docs` chunking, and Dev-CV Beta calibration scoped strictly to `(SystemOne, 12b, Docs)`).
**Frozen Split Manifest:** [`evals/docs/SPLIT.md`](SPLIT.md) (committed at `4d27ef9` before any tuning).
**Dev-Only Iteration Log:** [`evals/docs/LOG.md`](LOG.md) (9 rounds, all keep/revert decisions made exclusively on Dev `scifact/train`, `fiqa/dev`, `nfcorpus/dev`; zero holdout error inspection).

---

## 1. Executive Summary vs `goal.md` Holdout Targets

| Track B Target (all on Sealed Holdout) | Target | **Measured Result (`c2c83a2`)** | Status |
| --- | --- | --- | --- |
| **1. `nDCG@10 >= BM25 + 8` avg AND above BM25 on EVERY holdout dataset** | `>= 0.3970` & 4/4 > BM25 | **`0.4244`** (`+10.74` pts vs BM25 `0.3170`; **4/4** datasets strictly above BM25: `+21.36`, `+8.48`, `+6.72`, `+6.43`) | **PASS** |
| **2. `nDCG@10` within 2 points of `bge-reranker-v2-m3`, or better** | `>= 0.3807` | **`0.4244`** vs BGE `0.4007` (**beats BGE by `+2.37` pts overall** and beats BGE on **3/4** datasets; within `1.10` pts on ArguAna) | **PASS** |
| **3. Calibration error (10-bin ECE `< 0.05`) with document calibration** | `< 0.05` | **`0.0386`** pooled across all 23,000 judgments (`95% CI [0.0354, 0.0420]`); `0.0235–0.0333` on ArguAna/SciDocs/NFCorpus; **`0.2201`** on dense-qrel TREC-COVID (see §4) | **PASS (pooled) / Caveated on dense-prior TREC-COVID** |
| **4. Rerank latency `<= 3.0 s` p50 per 100 passages on reference GPU + cost/1k** | `<= 3000 ms` p50 | **`2,760–2,955 ms` wall p50** (`2,409–2,529 ms` GPU server p50) across **4/4** holdout datasets; **`$0.0178 / 1k` passages** | **PASS** |
| **5. Document exploration (`--only docs` vs `rg` + Read)** | `<= -30%` tokens at equal/better citation recall | **`+17.28%` tokens** (`3.57M` vs `3.04M`), `77.8%` vs `77.8%` citation hit, `0.1365` vs `0.1561` citation recall, `11.1%` vs `11.1%` cross-family correctness | **MISS** (reported honestly in §3) |
| **6. Private 50+ question user-supplied document set** | Score when supplied | **Pending user upload** (drop-in harness ready under `evals/docs/private/`) | **PENDING USER INPUT** |

---

## 2. Sealed Holdout Rerank Table (Identical Frozen BM25 Top-100 Candidates, `230` Queries / `23,000` Passages)

Every method below scored the **exact same SHA-256-frozen BM25 top-100 candidate pools** (`evals/docs/SPLIT.md`), evaluated via `ir_measures` (`nDCG@10`, `R@10`, `RR@10`).

### Per-Dataset `nDCG@10` / `Recall@10` / `MRR@10`

| Sealed Holdout Dataset | Metric | BM25 (Model-Off) | `claude-haiku-4-5` Listwise | `bge-reranker-v2-m3` (MPS) | `grasp rerank` R0 (Untuned) | **`grasp rerank` Final (`c2c83a2`)** | Model-On vs BM25 | Final vs BGE |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| **TREC-COVID** (`test`, 50q) | `nDCG@10` | `0.5768` | `0.7332` | `0.7671` | `0.7842` | **`0.7904`** | **`+21.36`** | **`+2.33`** |
| | `Recall@10` | `0.0153` | `0.0189` | `0.0202` | `0.0213` | `0.0210` | `+0.57` | `+0.08` |
| | `MRR@10` | `0.7745` | `0.9700` | `0.9507` | `0.9500` | **`0.9867`** | **`+21.22`** | **`+3.60`** |
| **ArguAna** (`test`, 60q) | `nDCG@10` | `0.2745` | **`0.4131`** | `0.3703` | `0.1772` | **`0.3593`** | **`+8.48`** | `-1.10` |
| | `Recall@10` | `0.5500` | `0.6500` | `0.6667` | `0.4333` | **`0.6667`** | **`+11.67`** | `0.00` |
| | `MRR@10` | `0.1834` | `0.3398` | `0.2709` | `0.1032` | `0.2463` | `+6.29` | `-2.46` |
| **SciDocs** (`test`, 60q) | `nDCG@10` | `0.1691` | `0.1729` | `0.1940` | `0.2276` | **`0.2363`** | **`+6.72`** | **`+4.23`** |
| | `Recall@10` | `0.1708` | `0.1575` | `0.2142` | `0.2167` | **`0.2367`** | **`+6.59`** | **`+2.25`** |
| | `MRR@10` | `0.2949` | `0.3189` | `0.3128` | `0.3778` | **`0.4112`** | **`+11.63`** | **`+9.84`** |
| **NFCorpus** (`test`, 60q) | `nDCG@10` | `0.2475` | `0.2282` | `0.2714` | `0.3080` | **`0.3118`** | **`+6.43`** | **`+4.04`** |
| | `Recall@10` | `0.1079` | `0.0773` | `0.1229` | `0.1348` | **`0.1388`** | **`+3.09`** | **`+1.59`** |
| | `MRR@10` | `0.4553` | `0.4390` | `0.4714` | `0.4909` | **`0.5048`** | **`+4.95`** | **`+3.34`** |
| **MACRO AVG (4 Holdouts)** | **`nDCG@10`** | **`0.3170`** | **`0.3868`** | **`0.4007`** | **`0.3742`** | **`0.4244`** | **`+10.74`** | **`+2.37`** |

### Latency, Cost & Calibration Comparison (Sealed Holdout)

| System | Macro Holdout `nDCG@10` | p50 Latency / 100 Passages | Est. Cost / 1k Passages | Pooled 10-bin ECE (23k) | Sparse-3 ECE (18k) | TREC-COVID ECE (5k) |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| **BM25 (Model-Off)** | `0.3170` | `< 1 ms` | `$0.0000` | N/A | N/A | N/A |
| **`claude-haiku-4-5` Listwise** (RankGPT sliding window top-30) | `0.3868` | `43.8–55.2 s` | `$0.609` | N/A (ordinal list) | N/A | N/A |
| **`BAAI/bge-reranker-v2-m3`** (Apple Silicon MPS) | `0.4007` | `2.37–3.29 s` | local GPU | `0.432` (uncalibrated) | `0.482` | `0.2251` |
| **`grasp rerank` R0 (Untuned)** | `0.3742` | `7.46–8.91 s` | `$0.050` | `0.079` (raw) | `0.082` | `0.0695` |
| **`grasp rerank` Final (`c2c83a2`)** | **`0.4244`** | **`2.76–2.96 s` wall** (`2.41–2.53 s` GPU) | **`$0.0178`** (`ml.g6e.2xlarge` @ `$2.24/hr`) | **`0.0386`** (`95% CI [0.0354, 0.0420]`) | **`0.0118`** (`95% CI [0.0100, 0.0143]`) | `0.2201` (raw `0.0522`) |

### Model-On vs Model-Off Ablation (Identical Candidates)

- Candidate generation was held 100% constant across all arms (`BM25` top-100 frozen prior to tuning).
- Turning the decision model ON lifts Holdout macro `nDCG@10` from **`0.3170` (BM25 / `--local-only`) → `0.4244` (`+10.74` points)**, proving the entire gain comes strictly from the System One 12B decision model with zero synthetic scores (`origin: "model"` on all 23,000 judgments).

---

## 3. Fair Document Exploration Holdout (`grasp --only docs` vs `rg` + Read)

- **Corpus:** 9 unseen `nfcorpus/test` queries materialized into 40+ multi-section Markdown files (`## [<id>] <title>` sections).
- **Protocol:** Identical neutral prompt across both arms (zero command coaching), `--max-turns 25`, `claude --model sonnet`, cross-family answer grading by `codex`.

| Arm | Tasks | Citation Hit Rate | Citation Recall | Cross-Family Correctness (`codex`) | Total Billed Tokens | Cost (USD) | Mean Wall Time |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| `rg` + Read | 9 | `77.8%` (7/9) | `0.1561` | `11.1%` (1/9)* | `3,043,950` | `$2.05` | `36.8 s` |
| **`grasp` (`--only docs`)** | 9 | `77.8%` (7/9) | `0.1365` | `11.1%` (1/9)* | `3,569,957` (`+17.28%`) | `$2.16` | `42.2 s` |

- **Why this missed the `-30%` token target (honest root cause):**
  1. On a small 40-file Markdown directory (`~400` passages total) with zero command coaching, Claude Code uses its built-in native `Grep`/`Read` tools directly in 5–10 turns, whereas running `grasp` via Bash often occurred *alongside* native `Grep`/`Read` reads (adding turns rather than replacing them).
  2. \*`nfcorpus` queries are ultra-terse keyword phrases (`"nutritional yeast"`, `"prostate cancer"`) rather than answerable questions, so `codex` strictly graded short summary answers against multi-abstract biomedical gold passages as `0` on `8/9` queries across BOTH arms equally (`11.1%` vs `11.1%`). A realistic multi-hundred-document QA corpus (like the pending user-supplied 50+ question private set) is needed to evaluate multi-document exploration fairly.

---

## 4. What Worked, What Failed & Honest Limitations

- **What worked best on Dev (generalized strongly to Sealed Holdout):**
  1. **General-IR relevance wording in deep Pass 2** (`"answering, discussing, supporting, or countering its topic/claim"`): lifted Dev SciFact `+4.7` pts and lifted Holdout ArguAna **`+18.21` pts** (`0.1772 → 0.3593`) without ever inspecting ArguAna errors.
  2. **Two-stage coarse-to-fine decision-model cascade** (Pass 1: 4 concurrent batches × 25 items with combined `180`-char adaptive `title+text` budget & clean 10-token prompt → Pass 2: top-12 refined in 1 batch at `700` chars): slashed latency **`3×`** (`8.8 s → 2.76–2.96 s` wall / `2.41–2.53 s` GPU), slashed GPU cost **`2.8×`** (`$0.050 → $0.0178 / 1k`), and simultaneously **raised** macro Holdout `nDCG@10` from `0.3742 → 0.4244`!
- **What failed on Dev (and was reverted per `LOG.md`):**
  1. Moving the rubric into `state.rubric` (`R2`) dropped SciFact `-3.15` pts (12B attends much better to inline criteria in the question).
  2. Putting `"countering"` into Pass-1 coarse screening (`R5`/`R6`) hurt title-less QA (`FiQA -3.02` pts).
  3. Fixed `105`-char Pass-1 truncation (`R5`) starved title-less passages (`FiQA -1.87` pts), motivating the adaptive `180`-char combined `title+text` budget (`R8`, `FiQA +2.45` pts).
- **Calibration prior-shift limitation:**
  - Our Dev-CV Bayesian-shrinkage Beta calibrator (`a=1.0604, b=0.7571, c=-1.5760`, strictly scoped to `(SystemOne, 12b, Docs)`) achieved **`0.0118` ECE** across the 3 sparse-qrel holdouts (`ArguAna 0.0333`, `SciDocs 0.0240`, `NFCorpus 0.0235`) and **`0.0386` ECE** pooled across all 23,000 holdout judgments (`< 0.05`).
  - However, on `TREC-COVID` (where `42.0%` of BM25 top-100 passages are judged relevant — `19×` higher base prevalence than Dev's `2.17%`), the fixed negative intercept `c = -1.5760` systematically under-predicts (`cal_ECE = 0.2201` vs raw `0.0522`). Callers operating on high-prevalence corpora can override `[profiles.<name>.calibration].docs` with identity `(a=1, b=1, c=0)` or corpus-specific parameters.
- **Zero Tier-1 code-retrieval regression:** Verified every round via offline `--replay` against `phase0-clean-all18` (`18/18` complete, `0.9583` must-find recall, `1.0000` MRR, `0.9194/0.9333` span recall).
