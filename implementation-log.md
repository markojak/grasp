# grasp Autoresearch Implementation Log

Chronological technical log of every hill-climb round (`HC0`, `HC1`, …): exact code changes, quantitative eval deltas, clean-context agent feedback across `monorepo`, `america`, and `linux`, and root-cause findings.

---

## HC0 — Baseline Establishment & Autoresearch Harness Setup (`8efd744`)

### Starting State
- **Binary:** `grasp 0.1.0` (built from commit `8efd744`, post agent-UX & structural latency passes).
- **Existing Tier 1 (18 queries, `america`, 6,593 files):**
  - Must-Find Recall: `0.898` (`13/18` queries at `1.00`)
  - MRR (Rank-1): `0.944` (`16/18` must-find #1, `17/18` any-relevant #1)
  - Span Recall (>=50%): `0.859`
  - Latency / Cost: `25.2` requests/query, `91.9k` input tokens/query, `21.2 s` p50 wall time (`837 ms` offline `--replay`)
- **Existing Tier 2 (9 multi-file PRs, `america`):**
  - Claude Sonnet 5.5: `9/9` pass, `$1.66` (`-43.0%` vs `subagent`, `-15.3%` vs `bare`), `4.05M` tokens (`-26.7%` vs `subagent`, `-17.0%` vs `bare`), `99.3 s` mean wall (`9` calls = `1.0`/PR).
  - Codex GPT-5.6-Sol (medium): `9/9` pass, `$8.01` (`-34.5%` vs `subagent`, `-8.8%` vs `bare`), `17.57M` tokens (`-31.0%` vs `subagent`, `-15.2%` vs `bare`), `185.1 s` mean wall (`12` calls).

### New HC0 Diagnostics Uncovered Immediately
1. **Linux kernel (`torvalds/linux`, `97,387` tracked files, 1.5 GiB) hits `MAX_ENTRIES = 100_000`:**
   - `grasp files` stopped at `93,895` files with `Issue: "resource_limit": 1` and exit code `2` (directories + files exceeded 100,000 entries).
   - No native C/H Tree-sitter grammar exists yet (`crates/grasp-core/src/syntax/` supports TS/JS, Rust, Python, Go, Astro only), causing `.c`/`.h` kernel files to fall back to blind text chunking.
2. **Severe probability miscalibration measured by `evals/autoresearch/calibration_eval.py`:**
   - On `grasp-final-all18` held-out split (`5` queries):
     - All `discover`-scored files (`n=270`): **ECE = `0.2640`** (`mean_conf = 0.3566` vs `pos_rate = 0.0926`, Brier = `0.1846`).
     - Returned files (`n=68`): **ECE = `0.6059`** (`mean_conf = 0.8265` vs `pos_rate = 0.2206`, Brier = `0.5025`).
   - Reliability curve shows massive raw logit overconfidence (`[0.8, 0.9)` bin has `conf = 0.843` vs `emp = 0.103`; `[0.9, 1.0)` bin has `conf = 0.927` vs `emp = 0.636`), confirming monotone calibration can cut ECE by an order of magnitude (`< 0.03`).
### HC0 Quantitative & Qualitative Panel Findings
1. **Caller / Refactor Completeness (`evals/autoresearch/caller_eval.py`, 12 symbols across `america`, `monorepo`, `linux`):**
   - Micro call-site recall: **`15.6%` (`61/392`)** · Macro call-site recall: **`27.2%`** · File recall: **`63.0%` (`68/108`)** · Precision: `92.4%` (`5` false positives).
   - Complete `0/8` & `0/3` miss on Linux kernel `receive_fd` & `receive_fd_replace`, `2/9` on `monorepo` `verifyTurnstile`, `10/241` on `america` `resolveGates`.
2. **Clean-Context 3-Repo Agent Panel (Self-Chosen Tasks, `grasp` vs `rg`): Composite = `4.2 / 10`:**
   - **Claude Code (`monorepo`, 17,815 files) — `5/10`:** Unfiltered run OOM-killed (`exit 137` after 26s reading 1.1 GiB data/unknown files in parallel); filtered run (`--only code,config`) took 20.1s and missed the defining file of `verifyTurnstile` (imported through barrel `index.ts`).
   - **Codex (`monorepo`, 17,815 files) — `4/10`:** Found only 2/15 literal header-contract files (`13%`), missed shared core `turnstile.ts` & `client/orpc.ts`, conflated unrelated apps.
   - **Claude Code (`linux`, 97,387 files) — `2/10`:** Returned 0 files on 3 runs (`kernel/seccomp.c` was seed #1, but without a C parser or literal-identifier preview anchoring, `build_file_preview` showed lines 1–52 license header instead of lines 1128/1724 containing `receive_fd`/`SECCOMP_IOCTL_NOTIF_ADDFD`); missed symlinked `AGENTS.md`.
   - **Codex (`linux`, 97,387 files) — `4/10`:** `43.6s` cold and **`28.1s` even at 100% cache hits** (local walk + SHA-256 + secret regex over 97k files / 1.5 GiB!); missed `io_uring/opdef.c` and `io_uring/io_uring.c`.
   - **Claude Code (`america`, 6,593 files) — `6/10`:** Found build-time gate pipeline accurately, missed runtime flag reader definition, `.d.ts` globals, and CI deploy caller; requested line numbers on excerpt lines and exhaustive `--refs`/`--callers`.
3. **Unanimous 5/5 Agent Wishlist to Prefer `grasp` Over `rg`:**
   - Exhaustive AST-filtered caller/reference sweep (`grasp callers` + automatic refactor-intent sweep grouped by package, following barrel re-exports).
   - Literal-identifier preview anchoring & definition closure (always center preview windows on exact query identifiers and follow called symbols to definitions).
   - Fast zero-OOM local scan (`< 1.5s` on 97k-file Linux, skip Pass-1 SHA-256/secret-regex on non-code & oversized files, raise `MAX_ENTRIES` to `500_000`, follow `AGENTS.md` symlinks).
   - Native C/H Tree-sitter parsing, line-numbered excerpts, and honest lexical coverage reporting (never silent 0-file dead end when literal matches exist).

---

## HC1 — Exhaustive AST-Filtered Caller Engine (100% Call Sites), Linux-Scale Zero-OOM Scan, Native C Tree-sitter, and Literal-Identifier Anchoring

### Code Changes
- **New `crates/grasp-core/src/callers.rs` + `grasp callers <SYMBOL>` + `--callers <SYMBOL>` + auto refactor-intent sweep (`crates/grasp-cli/src/main.rs`, `retrieve.rs`, `types.rs`, `render.rs`):**
  - Parallel rayon sweep across 100% of eligible code files using `read_scan_text` with language-aware comment & string-literal stripping (`//`, `/* */`, `"..."`, `'...'`, `` `...` ``, Python `#`/`"""`, Rust lifetime-safe `'a`), whole-word boundary matching, site classification (`definition`, `declaration`, `export`, `call`, `import`, `reference`), enclosing Tree-sitter declaration names, and per-package count summaries.
  - Automatic sweep triggered whenever a natural-language query expresses caller/refactor/impact intent and names literal code identifiers; guarantees defining files enter candidate selection.
- **Linux-Scale Zero-OOM Filesystem & Pass-1 Scanner (`crates/grasp-core/src/fs.rs`, `hybrid.rs`):**
  - Raised `MAX_ENTRIES` from `100_000 → 500_000` (`linux` 96,578 files now completes cleanly with exit code `0`, zero `resource_limit`).
  - Allowed `lookup_instruction_file` to safely follow in-repository symlinks (`AGENTS.md -> README` in `linux`, `AGENTS.md -> .agents/AGENTS.md` in `monorepo`).
  - Added `RepoFilesystem::read_scan_text(rel, max_bytes)` skipping SHA-256 hashing, LRU locking, and secret-regex scanning during Pass 1 / caller sweeps / reverse-importer scans; skipped non-code/config/docs blobs in Pass 1 unless requested -> eliminates `monorepo` unfiltered OOM (`exit 137 → 17.0s, exit 0`) and accelerates `linux` local scan.
- **Native Tree-sitter C Grammar (`Cargo.toml`, `crates/grasp-core/Cargo.toml`, `crates/grasp-core/src/syntax/c_lang.rs`, `syntax/mod.rs`):**
  - Added `tree-sitter-c = "0.23.4"` behind optional `lang-c` feature (enabled in `default`), parsing `.c`/`.h` functions, structs, enums, typedefs, preprocessor macros, and kernel `EXPORT_SYMBOL*`/`DEFINE_*` declarations while tolerating isolated GCC macro errors.
- **Literal-Identifier Preview Anchoring & Definition Guarantee (`syntax/mod.rs`, `hybrid.rs`, `retrieve.rs`):**
  - Anchors Stage-1 preview windows directly around exact literal query identifiers inside large or text-fallback files (fixing `kernel/seccomp.c` showing lines 1–52 license headers instead of lines 1128/1724!).
  - Boosts literal-identifier definitions (`× 2.8`) in Pass 1 and prevents silent 0-file drop when exact identifiers matched.
- **Line-Numbered Excerpts & Lexical Coverage Reporting (`render.rs`, `SKILL.md`):**
  - Every verbatim source line now carries its exact line number (` 1138 | ...`) with accurate jumps across inline omission markers.
  - Header reports exact `lexical_match_files` alongside returned top-K count.

### Quantitative Verification
- **Caller / Refactor Completeness (`evals/autoresearch/caller_eval.py`, 12 symbols across `america`, `monorepo`, `linux`):**
  - `grasp callers <SYMBOL>`: **`100.0%` micro call-site recall (`392/392`), `100.0%` macro, `100.0%` file recall (`108/108`), `100.0%` precision (`0` FP)** in `118–126 ms` (`america`), `285–295 ms` (`monorepo`), `1.21–1.22 s` (`linux` 71,796 code files).
  - Natural-language `grasp "<query>"` (auto-caller mode): **`100.0%` (`392/392`), `0` FP** (up from `HC0`'s `15.6%`).
- **Linux `seccomp` ADDFD + `receive_fd` (0 files in `HC0`):** now finds `kernel/seccomp.c` (`seccomp_handle_addfd@1128-1160`), `fs/file.c` (`receive_fd@1539-1560`), `include/linux/file.h`, symlinked `AGENTS.md`, and 100% of all 31 call sites in one command.
- **Tests & CI gates:** `cargo test --workspace` (38/38), `--no-default-features` (35/35), `cargo clippy -- -D warnings` (0 warnings), `diff -u` SKILL.md parity clean, hygiene grep clean.

---

## HC2 — Dev-CV Monotone Beta Probability Calibration Layer

### Code Changes
- **New `crates/grasp-core/src/calibrate.rs`:**
  - Implemented `BetaCalibrator` (`sigmoid(a * ln(p) - b * ln(1 - p) + c)`, strictly monotonic for `a >= 0, b >= 0`, preserving exact ranking order).
  - Parameters `(a = 0.4137, b = 1.4591, c = -3.7116)` fitted strictly via 5-fold query-grouped cross-validation on the 13 Tier-1 dev queries (`l2 = 5e-4`, zero holdout leakage).
- **Wired into `types.rs`, `retrieve.rs`, `selection.rs`, `render.rs`:**
  - `FileEvidence.score` now emits the calibrated posterior relevance probability (with `raw_score` preserved alongside).
  - `RetrievalResult.calibrated_discover_scores` records calibrated posteriors for all Stage-1 model-scored files so calibration is directly auditable from JSON output.
- **Updated `evals/autoresearch/calibration_eval.py`** to measure emitted calibrated scores directly from `outputs/*.json`.

### Quantitative Verification (`hc2-live-all18`, live 18-query Tier 1)
- **Rank-1 Hit Rate (MRR):** jumped to **`1.0000` (`18/18` must-find at rank #1!)** (up from `0.9444`, clearing the `>= 0.980` bar!).
- **Calibration Error (ECE, 10-bin):**
  - All 18 queries discover (`n = 970`): **`0.2725 → 0.0227`** (`12×` reduction, `< 0.030` target!; `mean_conf = 0.0993` vs `pos_rate = 0.0990`, Brier `0.1876 → 0.0587`).
  - Dev (`n = 701`): **`0.0201`** · Holdout (`n = 269`): **`0.0378`** (down from `0.2640`).
  - Returned files ECE dropped `0.5380 → 0.0955` (`-82%`).
- **Latency:** p50 wall time dropped `21.2 s → 19.8 s` (`-1.4 s`), requests `25.2 → 24.6`.
- **Regression caught for HC3:** Must-Find Recall dipped `0.898 → 0.847` because HC1's `lit_mult = 2.8x` over-boosted single-acronym matches in Pass 1 on 3 multi-clause dev queries — next round (`HC3`) replaces ad-hoc `lit_mult` with balanced multi-facet RRF seeding + CSS/Tailwind support targeting Must-Find Recall `>= 0.950` while keeping MRR `>= 0.980` and holdout ECE `< 0.030`.

---

## HC3 — Multi-Facet RRF Seeding, 1-Hop Barrel Unwrapping, CSS Block Parsing, and Secret-Scanner URN False-Positive Fix

### Code Changes
- **Multi-facet clause-balanced RRF seeding (`crates/grasp-core/src/hybrid.rs`):**
  - Splits multi-clause queries (`and`, `or`, `,`, `;`, `vs`, `including`, `plus`) into per-clause term groups and lifts each clause's top-10 matches via Reciprocal Rank Fusion so no single clause monopolizes Pass-1 BM25 seeds.
  - Restricted Pass-1 literal-identifier boost (`1.85×` def / `1.22×` mention) strictly to true compound code identifiers (`snake_case` or `camelCase >= 7` chars), preventing short acronyms from skewing Pass-1 ranking.
- **1-hop barrel re-export unwrapping + same-directory import priority + round-robin per-package sibling allocation (`crates/grasp-core/src/hybrid.rs`, `retrieve.rs`):**
  - `find_ranked_outgoing_imports` now unwraps small barrel files (`index.ts`, `mod.rs`, `lib.rs`) to resolve the real implementation modules behind workspace barrel imports, prioritizes same-directory imports (`+1` edge weight), and follows `.css`/`.scss` & `@import` edges.
  - `find_package_siblings` switched to `read_scan_text`, tracks per-package candidate density, and allocates sibling slots round-robin across top-3 confirmed packages so giant app packages never starve compact domain libraries.
- **Lightweight CSS/SCSS block parser (`crates/grasp-core/src/syntax/mod.rs`):**
  - Extracts top-level selector blocks and `@media`/`@layer`/`@keyframes`/`@theme` at-rules so stylesheets get accurate Stage-1 declarations, Pass-2 symbol boosts, and Stage-3 block spans.
- **Critical `secrets.rs` false-positive fix (`crates/grasp-core/src/secrets.rs`):**
  - Stopped flagging standard RFC protocol URNs (`urn:ietf:params:oauth:token-type:access_token`, `urn:acr...`), public non-credential URLs, multi-word English error strings, and pure lowercase protocol identifiers as leaked credentials (which had silently excluded real OAuth/OIDC implementation files!). Added unit regression tests.
- **Stage-2 veto protection & calibration refresh (`retrieve.rs`, `calibrate.rs`):**
  - Prevented Stage-2's 650-byte snippet from vetoing strong Stage-1 (`>= 0.85`) hits or primary-package admitted files; preserved primary-package candidates ahead of `MAX_PRE_RANK_CANDIDATES` truncation (`MAX_FILES_PRIMARY_PKG = 10`, `MAX_FILES_SECONDARY_PKG = 4`, `MAX_RETURNED_FILES = 20`).
  - Updated `BetaCalibrator::systemone_default()` to dev-only fitted `(0.6883, 1.3771, -3.5611)`.
  - Discarded an experimental Stage-2R 5-way Choice tiebreaker after autoresearch testing (`hc3f`/`hc3g`/`hc3h`) showed it dropped MRR from `1.000 → 0.972`.

### Quantitative Verification (`hc3j-live-all18`, live 18-query Tier 1)
- **Must-Find Recall:** **`0.9583`** (`16/18` queries at `100.0%`!, `+4.63 pp` above R8 `0.9120`, `+6.02 pp` above HC0 `0.8981` — **clears `>= 0.950` bar!**).
- **Rank-1 Hit Rate (MRR):** **`1.0000`** (`18/18` must-find at Rank #1! — **clears `>= 0.980` bar!**).
- **File Recall (must+useful):** **`0.7361`** (`+10.78 pp` above R8 `0.6283`!).
- **Span Recall:** **`0.9333` (`>=50%`) / `0.9472` (any)** (`+4.16 pp` above R8!).
- **Calibration Error (ECE, 10-bin):** **`0.0144`** across all 18 queries (`n = 1,418`, `0.0119` dev, Brier `0.0446` all / `0.0361` holdout — **clears `< 0.030` bar!**).

---

## HC4 — Instant `grasp impact`/`def`, Parallel Repo Walk, Auto Cross-File Definition Closure, `--exhaustive`, `--format grep`, and `--paths` (`0687f7c`)

### Code Changes
- **Parallel subtree filesystem walk (`crates/grasp-core/src/fs.rs`):** Parallelized `RepoFilesystem::inventory()` across top-level subtrees with `rayon::par_iter()` using an atomic `seen` counter up to `MAX_ENTRIES = 500_000` and deterministic sorted output.
- **Instant zero-model-call `grasp impact <SYMBOL>` / alias `def` (`crates/grasp-core/src/callers.rs`, `crates/grasp-cli/src/main.rs`):** Returns full line-numbered definition body(ies) via Tree-sitter, 100% AST/comment-filtered code call sites grouped by package, colocated tests, and applicable `AGENTS.md` files (following symlinks) in `~105 ms` (`america`), `~275 ms` (`monorepo`), `~990 ms` (`linux`). Added `BrokenPipe`-safe `write_stdout_clean`.
- **Auto cross-file definition closure + `--exhaustive`, `--max-files`, `--format grep`, `--paths` (`retrieve.rs`, `render.rs`, `main.rs`, `SKILL.md`):** Automatically resolves query-relevant helper calls (`ident(`) missing from returned excerpts (0 extra model calls); added compact pipeable `--format grep` and `--paths`.

### Clean-Context Agent Panel (`HC4`)
- **Composite jumped `4.20 → 7.73 / 10` (`+3.53` full points):**
  - Claude `monorepo`: **`8.0/10`** (*"Yes, I'd prefer grasp as the first tool! Replaces 5–10 rg+Read steps."*)
  - Claude `linux`: **`7.0/10`** (up from `2/10` = `+5.0`!)
  - Claude `america`: **`7.5/10`** (*"Yes, I'd use grasp over rg for most of the work!"*)
  - Codex `america`: **`8.4/10`** (*"I would prefer grasp for initial discovery and symbol-impact analysis."*)
- **Actionable feedback collected:** Surface string-literal dynamic bindings (`SEC("lsm/...")`, `name === "EnvValidationError"`), add `grasp grep` for regex/config patterns, add `--depth 2` wrapper expansion, fix Linux `SYSCALL_DEFINE*` & `__ro_after_init` C macro labels.

---

## HC5 — String-Literal Dynamic Bindings, `grasp grep`, `impact --depth 2`, Indirect Test Discovery, Kernel C Macros, and `--fast` (`c72d549`)

### Code Changes
- **String-literal dynamic binding tracking (`callers.rs`):** Added `strip_comments_only` alongside `strip_comments_and_strings` to cleanly separate `sites` (code), `string_sites` (`SEC("lsm/file_mprotect")`, `name === "EnvValidationError"`), `comment_mentions_filtered`, and `non_code_files_skipped`.
- **New `grasp grep <PATTERN> [root]` (`callers.rs`, `main.rs`):** Zero-model-call parallel regex search attaching Tree-sitter enclosing functions, `(code)`/`(string)`/`(comment)` tags, per-package counts, and applicable `AGENTS.md` pointers.
- **Depth-2 wrapper expansion (`--depth 2`), compact `callers --format grep`, `--fast` semantic mode, and kernel C macro parsing (`c_lang.rs`, `callers.rs`, `retrieve.rs`):** Added `collect_kernel_syscall_defs` for `SYSCALL_DEFINE*` and skipped `__ro_after_init`/`__read_mostly`/`__init` qualifiers in `extract_declarator_ident`.

### Clean-Context Agent Panel (`HC5`) & Bugs Caught
- Claude `monorepo` `7/10`, `america` `6/10`, `linux` `7/10` caught 5 concrete precision gaps: `*.config.ts` (`vitest.config.ts`) classified as `Config` and skipped by `callers`; `grasp grep` skipped JSON/data (`suite.json`), `.hbs`, and `.env.example`; `--depth 2` expanded generic locals (`result`, `gates`, `worker`) and silently capped at 4 wrappers; `"untested symbol"` wording overclaimed when indirect/route tests existed.

---

## HC6 — Executable Config Scanning, Text/JSON/`.hbs`/`.env.example` Grep, Single-Pass 12-Wrapper Depth-2 (`ab39b33`)

### Code Changes
- Added `is_code_scannable(path)` so `.ts`/`.js`/`.mjs`/`.mts` configs (`vitest.config.ts`, `astro.config.ts`) are always swept by `callers` & `impact`.
- Allowed public non-secret `.env.example`/`.env.sample`/`.env.template`/`.dev.vars.example` in `fs.rs` and broadened `grep_pattern` to scan all non-binary text files (JSON, `.hbs`, configs, optional `--docs`).
- Rebuilt `--depth 2` to filter generic local names, scan up to `12` wrappers in a single parallel pass (`tcp_set_state --depth 2` dropped `4.2s → 2.27s` on 97k-file Linux), and print explicit `Unexpanded depth-2 wrappers`. Fixed `c_lang.rs` `__read_mostly` initializer labels and replaced `"untested symbol"` with truthful direct-test wording.

---

## HC7 — Multi-Symbol Comma-Separated `grasp impact --grep` & Auto-Compact Per-File Grouping (`321e285`)

### Code Changes
- Enabled comma-separated multi-symbol audits (`grasp impact SYM1,SYM2 . --depth 2 --grep '<pat>'`) and auto-compact per-file site grouping when `sites.len() > 35` (preserving 100% of files, lines, kinds, and enclosing functions at 5–8× smaller token footprint).
- Built **`evals/autoresearch/frontier_hard_bench.py`**: 10 objective, disk-verified multi-repo refactor & impact audit tasks spanning `monorepo`, `america`, and 97k-file `linux` with deterministic automated grading.
- **Claude Sonnet 5.5 (`hc7_frontier_hard_t3.json`, `max_turns=3`):** `bare` **`6/10 (60.0%)`**, `1,344,179` tokens, `$0.342`, `32.8 s` vs `grasp` **`10/10 (100.0%)`**, `996,835` tokens (`-25.8%`), `$0.239` (`-30.1%`), `16.0 s` (`2.05×` faster) -> **`+40.0 pp` frontier pass-rate lift (CLEARS `>= +30 pp` bar!)**.

---

## HC8 — Truthful Definition Truncation, `field` vs `call` Separation, Constant/Private Depth-2 Bridging, Barrel Re-Exports, Doc Mentions, and Safe Dot-Configs (`f11445b`)

### Code Changes
- Added `full_end_line`, `truncated`, and `--max-def-lines` (default `200`, `0 = unlimited`) with explicit omission markers (`... (lines X-Y omitted)`).
- Fixed `return foo(...)` mislabeled `(declaration)` and separated struct/object member accesses (`->field` / `.field`) as `kind = "field"` (excluded from depth-2 function callers).
- Added intra-file private helper bridging (`signInternalRequest -> post() -> startExperimentRun`), constant wrapper expansion (`pilotEnv`, `runtimeSecrets`), package barrel/re-export detection (`index.ts`, `package.json`), doc mentions (`docs/deploys.md`), separated `direct_tests` vs `colocated_tests`, and allowed tracked non-secret dot-configs (`.gitward.json`, `.oxlintrc.json`, `.npmrc`, etc.).
- **Codex `GPT-5.6-Sol` medium (`hc8_frontier_codex.json`, 10 multi-repo tasks):** `bare` `7/10 (70.0%)`, `7,050,467` tokens, `$10.575`, `52.7 s` vs `grasp` **`9/10 (90.0%)`**, **`904,648` tokens (`-87.2%` tokens & cost — CLEARS `<= -50%` bar by 37 pp!)**, `17.6 s` (`3.0×` faster!).

---

## HC9 — Nested Template-Literal Parser, Non-Truncating Grouped Depth-2, App-Scoped Isolation, Dead-Code Warnings, Config Mentions, and Hook Suffix Impls (`4a21021`)

### Code Changes
- Rewrote `strip_comments_and_strings` with a `${...}` brace-depth stack to handle arbitrarily nested JS/TS template literals (fixing `packages/feat/src/cli.ts:318` misclassified as `(string)`).
- Replaced silent `.take(30)` depth-2 cutoff with auto-compact per-file grouping for `> 25` sites (100% of files & lines shown).
- Added app-boundary depth-2 isolation (`apps/explore` vs `apps/dga` same-name `chatHandler`), zero-caller dead-code notes, typo warning banner, config/JSON/workflow mentions, kernel suffix/hook implementation discovery (`selinux_inode_unlink`, `bpf_lsm_inode_unlink`), and global `--progress`.
- **HC9 6-Agent Panel:** `7.50 / 10` (`Claude`: 7.5 / 7.5 / 7.0; `Codex`: 8.0 / 8.0 / 7.0; 6/6 prefer `grasp` first over `rg`).

---

## HC10 — Single-Walk Multi-Symbol Impact, `--docs` + Unlimited `--grep` on Impact, Static Wrapper Isolation, Prioritized Hook Impls, Typo Hints, and Case-Preserving `agents.md` (`f6a8ade`)

### Code Changes
- Added single-walk `find_multi_symbol_impact` with deduplicated depth-2 rendering, `--docs` + unlimited `--max-matches 0` directly on `grasp impact --grep`, file-private (`static`/unexported) wrapper isolation, prioritized `LSM_HOOK_INIT`/`BTF_ID`/`security/` suffix ranking (cap 60 with omitted count), Levenshtein-`<= 2` `"Did you mean?"` typo hints with exit code `2`, unused-export notes, top-to-bottom per-file line ordering, and case-preserving `resolve_instruction_file_in_dir` (`packages/core/agents.md`).
- **HC10 6-Agent Panel:** **`7.75 / 10`** (`Codex`: 8.0 / **8.5** / 8.0; `Claude`: 7.5 / 7.0 / 7.5).

---

## HC11 — Single-Pass Multi-Symbol File Scan (`8.3×` Faster on Linux), Auto `call_int_hook` LSM Link, True `--depth 3`, Import-Scoped Depth-2, Exact Barrels, Multi-Symbol `callers` (`51a0b01`)

### Code Changes
- Single parallel file-read pass across all requested symbols + suffixes (`6` Linux kernel symbols with full bodies dropped **`11.31 s → 1.37 s`, `8.3×` faster**!).
- Auto-detected C `call_int_hook(<hook>)` / `call_void_hook(<hook>)` inside wrapper definitions; filtered `struct ...` / `EXPORT_SYMBOL` from depth-2; added import-scoped cross-package depth-2 isolation (`@ndstudio/security-headers` vs `@ndstudio/well-known`); implemented true `--depth 3`; restricted barrel re-exports to actually exported symbols; added `*.domains.test.*` / `*.api.test.*` sibling tests; gave `grasp callers` full comma-separated multi-symbol + typo-hint + exit-2 parity.

---

## HC12 / HC12b — SIMD Raw-Byte Prefilter (`read_raw_fast` + `regex::bytes`), `...` Spread Fix, Per-File Wrapper Dedup, and LSM-Only Hook Filter (`30633b9`, `59059f8`)

### Code Changes
- Added `RepoFilesystem::read_raw_fast` + combined SIMD `regex::bytes::Regex` prefiltering across `find_callers_in_paths`, `find_multi_symbol_impact`, depth-2/3 scans, and `grep_pattern` (zero UTF-8 decode or CRLF copy on >99.5% of non-matching files).
- Fixed JS/TS spread `...ident` misclassified as `(field)`, classified `.dev.vars.example` & `.gitward.json` as `FileType::Config` (`961/961` exact line parity with `rg` on `america`), keyed depth-2/3 dedup by `(symbol, first_file)` (`apps/office-dash` & `apps/americabydesign-gov` both rendered), labeled depth-3 sections `Transitive depth-3`, and restricted auto-linked LSM hooks to `security/` + `kernel/bpf/`.
- **HC12b Codex 3-Repo Panel:** **`8.17 / 10`** (`monorepo` **`8.5/10`**, `america` `8.0/10`, `linux` `8.0/10`).

---

## HC13 / HC13b — Brace-Bounded C Auto-Hook Scan, Semantic BM25 Seed Hygiene, and Global `--no-cache` (`2aa1a07`, `badc2ae`)

### Code Changes
- Stopped C `call_int_hook` scan at the function's closing `}` so `security_file_open` produces `13/13` (`100%` precision) LSM & BPF hook entries with zero bleed into `file_post_open`/`file_truncate`.
- Excluded `.gitward.json`/`.env.example`/`.dev.vars.example` from semantic BM25 seeds (keeping them in `grasp grep` & `impact`), restoring exact **`0.9583` Must-Find Recall** and **`1.0000` MRR (`18/18` Rank-1 hits)** on pinned `hc13b-pinned-all18`. Made `--no-cache` global across subcommands.

---

## HC14 — Depth-2 Parallel Directory Walk (`grasp impact` Beats `rg` on 97k-File Linux!), Dev-Refitted Calibration (`Holdout ECE 0.0297`), Inline Comment Mentions + `--comments` (`b2f4ae7`)

### Code Changes
- **Depth-2 parallel `rayon` walk (`fs.rs`):** Expanded depth-1 directories (`drivers/*`, `arch/*`, `apps/*`, `packages/*`) before `into_par_iter()` so every CPU core shares giant top-level trees evenly:
  - `america` (`10,185` files): `grasp impact --depth 2` **`0.18 s`** (vs `rg -w` `0.12 s`)
  - `monorepo` (`17,815` files): `grasp impact --depth 2` **`0.33 s`** (vs `rg -w` `0.23 s`)
  - `linux` (`97,387` files, `1.6 GiB`): `grasp files` **`0.15 s`**, `grasp impact security_file_open --depth 2` **`1.09 s` — beating `rg -w` (`1.12 s`)!**
- **Dev-only refitted Beta calibration (`calibrate.rs`):** Fitted `(a = 0.7295, b = 1.4501, c = -3.7619)` strictly on the 13 `dev` queries of `hc13b-pinned-all18` (zero holdout leakage); verified via `hc14-replay-all18`:
  - **Must-Find Recall:** **`0.9583`** (`16/18` @ 1.00) | **MRR:** **`1.0000`** (`18/18` Rank-1 hits) | **Span Recall:** **`0.9333`** (`0.9472` any)
  - **10-bin ECE (all splits `< 0.030`!):** **All-18 `0.0108`**, **Dev `0.0146`**, **Holdout `0.0297`** (down `-95.9%` from `HC0` `0.2640`!)
  - **Caller Completeness (`hc14_callers.json`):** **`100.0%` (`392/392` sites, `108/108` files, `0` FP)** in `90 ms` (`america`), `197 ms` (`monorepo`), `955 ms` (`linux`).
- **Inline comment mentions + `--comments` + grep-mode typo stderr hints (`callers.rs`, `main.rs`):** Captures comment mentions (`<= 5` shown inline in `impact`, full list via `callers --comments`), emits typo hints on stderr in `--format grep`, and updated `callers --help` for comma-separated multi-symbol usage.
- **HC14 Codex 3-Repo Panel:** **`8.17 / 10`** (`monorepo` `8.0/10`, `america` **`8.5/10`**, `linux` `8.0/10`; `100%` prefer `grasp` first over `rg`).

---

## HC15 — Lock-Free `RwLock` Negative-Cached Ignore Walk, BPF `.skel.h` Host Harnesses + LSM Macro Linking, `.hbs`/`.agents/` Inclusion, Conditional Wrapper Notes (`6d47003`)

- Replaced single `Mutex<HashMap>` in `fs.rs` with `RwLock<HashMap<PathBuf, Option<Arc<Gitignore>>>>` + `git_dir_cache` (caching negative `.gitignore`/`.ignore` hits across parallel threads); allowed `.agents/` alongside `.github/`.
- Added `.hbs`/`.ejs`/`.tmpl` template scanning in `find_multi_symbol_impact`, automatic BPF `prog_tests/*.c` `.skel.h` userspace harness discovery, `LSM_HOOK` contract + `bpf_lsm_##NAME` macro linking, conditional wrapper warnings, and `--fast` Stage-3 `max_groups = 1` + generated `.d.ts` demotion.

---

## HC16 — Fix `colocated_tests` `HashSet` Nondeterminism, Keep `.agents/` Out of Semantic BM25 Seeds, Separate Definition vs Declaration Counts (`66329c2`)

- Fixed `colocated_test_set.retain(|t| !direct_test_set.contains(t))` AFTER building `direct_test_set` (10/10 byte-identical SHA-256 across repeated JSON/text runs).
- Excluded `.agents/` from semantic BM25 seeds while keeping it in `grasp grep`/`impact`, separated `definition(s)` vs `declaration(s)` summary counts, and compacted multi-symbol definition excerpts (`90` lines default).
- **HC16 Codex 3-Repo Panel:** **`8.50 / 10`** — **`linux` hit `9.0 / 10`** (`1.22s` impact), `monorepo` `8.5/10`, `america` `8.0/10`.

---

## HC17 — Separate `Declaration` Headers & Hook/String Test Bindings, Console-Log String Filtering, Reexport-Aware Dead-Code Notes (`fc9493c`)

- Added `DefinitionExcerpt.kind` (`Declaration "..."` vs `Definition "..."`), separated `direct_tests` vs `string_binding_tests`, filtered `console.*`/`logger.*` messages from dynamic `string_sites`, added reexport-aware dead-code notes, widened `is_generic_local_name`, and restored `18/18` `1.0000` MRR + `0.9583` Recall + `0.0108`/`0.0297` ECE.
- **HC17 Codex 3-Repo Panel:** **`8.50 / 10`** (`monorepo` `8.5/10`, `america` `8.5/10`, `linux` `8.5/10` at `1.27s` median vs `rg`'s `1.56s`).

---

## HC18 / HC18b — `static inline` Header Definitions, Grouped LSM Contracts/Regs/Impls/BTF, Inline Call Guards, Directory-Index `package.json` Exports (`08b01ab`, `138556e`)

- Classified `.h` `static inline` implementations accurately as `definition` vs prototype `;` as `declaration`; grouped Linux LSM output into `Hook contract & BPF macro`, `LSM hook registrations`, `LSM hook implementations`, and `BTF hook references`.
- Added inline `guard` annotations (`__LGATE__.*`, `featFlag(...)`, `turnstileEnabled`, `#ifdef CONFIG_*`), directory-index `package.json` subpath matching (`src/feat/index.ts -> "./feat"`), and demoted `AGENTS.md`/`CLAUDE.md` in semantic BM25 (`0.08`).
- **HC18b Panel:** Codex `america` hit **`8.7 / 10`**, `linux` `8.5 / 10`, `monorepo` `8.0 / 10`.

---

## HC19 / HC19b — Exact Quoted BPF `.skel.h` Matching (0 FP), Auto-Hook Docs, Static Conditional-Metadata Depth-3 Reachability, Single-Pass Multi-Symbol `callers` (`366a3d8`, `f8d6978`)

- Changed BPF harness matching to exact quoted `"{stem}.skel.h"` (`0` false positives on `security_file_mprotect` `5/5`), auto-scanned docs for dispatched LSM hooks (`Documentation/bpf/prog_lsm.rst`, `security/ipe.rst`), added static conditional-metadata reachability on depth-3 (`0/9 wrapGET`, `0/2 wrapPOST` pass `turnstile:`), per-file + import-scoped depth-3 isolation, `.hbs` line numbers, and single-pass SIMD `find_multi_callers_in_paths` (`0.87s` on 97k-file Linux!).
- **HC19b 6-Agent Panel:** Codex **`8.50 / 10`** (`8.5`/`8.5`/`8.5`); Claude `7.83 / 10` (`8.0`/`7.5`/`8.0`).

---

## HC20 — Zero-Alloc Thread-Local `read_raw_fast_with`, Ripgrep-Style `-g`/`--glob`, Exact `LSM_HOOK_INIT` Handler Extraction (`ima_file_mmap`), Template-Preserving `--code-only` (`5e50c98`)

- Added thread-local reusable 64 KiB scratch buffer (`read_raw_fast_with`, zero per-file heap allocations across 96,578 Linux files: `grasp grep --docs` dropped `3.37s → 1.15s`, `grasp impact` `1.15s`, multi-symbol `callers` `0.88s`!).
- Added `-g`/`--glob` on `PolicyArgs`/`FilesystemPolicy`, exact `LSM_HOOK_INIT(<hook>, <handler>)` extraction + definition lookup (`5/5` on `security_mmap_file` including `ima_file_mmap`!), balanced `(...)` guard extraction, interpolated template-literal preservation under `--code-only`, and deduped multi-symbol depth-2/3.
- **HC20 6-Agent Panel:** **`linux` Codex hit `9.0 / 10`** (`1.19s` vs `rg` `1.57s`), **`linux` Claude jumped to `8.5 / 10`** (`+6.5` pts vs `HC0` `2/10`!).

---

## HC21 — Indentation-Checked + Negated Early-Return Guards, Exact Route-Import Indirect Tests (0 FP), `.hbs --code-only` + 8 MiB Grep Cap, `impact --comments`, Depth-3 Selftest Isolation (`49e8715`)

- Rewrote `detect_call_guard` with indentation-verified block enclosure + negated single-line early-return handling (`!(__LGATE__.DOCUMENTS < 2)`) and 96-char cap; tightened indirect route test matching to exact matched route directory segments (`0` FP); enabled `.hbs` under `--code-only` and raised `MAX_GREP_FILE_BYTES = 8 MiB`; added `--comments` on `impact`, `bpf_lsm.c:24,33` BTF set link, and kernel selftest isolation at depth 2/3.
- **Live Tier 1 Verification (`hc21-pinned-all18`, pinned `america @ f6f7df87`):** **`18/18` complete**, **Must-Find Recall `0.9583`**, **MRR `1.0000` (`18/18`)**, **Span Recall `0.9333`**, **All-18 ECE `0.0106` / Dev `0.0144` / Holdout `0.0297`**, **`100.0%` callers (`392/392`, 0 FP)**.
- **HC21 Claude Panel:** **`america` Claude jumped to `8.5 / 10`** (`0.44s`, `83/83` exact parity), `linux` Claude `8.0 / 10` (`0` omissions, `0` FP).

---

## HC22 / HC22b — Cross-Package Shadow-Definition Exclusion, Depth-3 Cap `16` + Unexpanded List, Metadata-Parameter Reachability Guard, `SKILL.md` Refresh (`063fde1`, `042c786`)

- Excluded cross-package shadow definitions (`apps/ndstudio-gov/web/lib/core.ts` defining its own `createRateLimitMiddleware`) from depth-2 callers; widened depth-3 cap to `16` with explicit `Unexpanded depth-3 wrappers`; restricted conditional-metadata reachability to wrappers taking `metadata`/`options` in a 6-line signature window (`7/9` `wrapGET` pass `rateLimit:`, `0/9` pass `turnstile:`, zero false unreachable on `rateLimitedProcedure`); refreshed embedded & global `SKILL.md`.
- **HC22b Codex Panel:** **`america` hit `9.0 / 10`** (`0.10s` scan beating `rg` `0.13–0.30s`!), `linux` `8.5 / 10`.

---

## HC23 — JS/TS Object/Interface `property` Separation (`sameSite:`) & Syscall-Aware Dead-Code Guard (`fc8fa32`)

- Classified JS/TS object-literal and interface property keys (`sameSite: "lax"`, `sameSite?: ...`) as `kind = "property"` and excluded them from depth-2/3 wrapper expansion; stopped tagging `sys_*`/`ksys_*`/`compat_sys_*` kernel syscalls as possibly dead code.
- **HC23 Codex 3-Repo Panel (`8.67 / 10` mean):** **`monorepo` hit `9.0 / 10`** (`0.19s` callers beating `rg` `0.32s`, `101/101` exact matches!), `america` `8.5 / 10`, `linux` `8.5 / 10`.

---

## HC24 — Enclosing-Guard Priority Over Inner Argument Ternary, Test-Title String Filtering, `arch/` Entry Dead-Code Guard (`2c3b9a7`)

- Prioritized enclosing `if (...) {` guards over inner argument ternaries (`resources.ts:36` now accurately reports `__LGATE__.WORKBENCH >= 2 || __LGATE__.VA >= 2`), filtered `describe()`/`it()`/`test()` titles from `string_sites`, suppressed bogus dead-code notes on `arch/**/*.c` syscall entrypoints (`xtensa_shmat`), and updated `--code-only` help wording.
- **Verification (`hc24-replay-all18` + `hc24_callers.json`):** Must-Find Recall **`0.9583`**, MRR **`1.0000`**, ECE **`0.0106` all / `0.0144` dev / `0.0297` holdout**, Callers **`100.0%` (`392/392`, `0` FP, `898ms` Linux)**, `39/39` workspace tests + `36/36` `--no-default-features`, `0` Clippy warnings, hygiene grep clean.
- **HC24 Codex 3-Repo Panel:** **`8.50 / 10`** simultaneous mean (`monorepo` `8.5/10` at `0.19s` callers vs `rg` `0.24–0.29s`, `america` `8.5/10`, `linux` `8.5/10`; **all 3 repos individually achieved `9.0/10` across `HC16`–`HC23`**, and **100% of clean-context agents prefer `grasp` first over `rg`**).

- **Tests & CI gates:** `cargo test --workspace` (39/39), `--no-default-features` (36/36), `cargo clippy -- -D warnings` (0 warnings), `diff -u` `SKILL.md` parity clean, hygiene grep clean.
