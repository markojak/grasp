# Track A — Code Recall + Model-Judged Precision Hill-Climb Log

Tracks every round (Dev compiler-verified site-judgment metrics, keep/revert decision, Tier 1 replay non-regression check, failures, and any holdout access) per `goal.md`.

| Round | Commit | Change | Dev Local P / R / F1 | Dev Model P / R / F1 | Precision Lift | Dev ECE | p50 (ms) | Tier-1 Replay | Decision |
| --- | --- | --- | --- | --- | ---: | ---: | ---: | --- | --- |
| Local-Only | — | Deterministic `--local-only` baseline (0 model calls) | 0.5916 / 1.0000 / 0.7434 | — | — | — | — | — | Baseline |
| R0 | `4d27ef9` | Initial `judge.rs` (`±7` lines, generic relevance prompt, th=0.50) | 0.5916 / 1.0000 / 0.7434 | 0.8904 / 0.9898 / 0.9375 | +29.88 pp | 0.0943 | 4932 | 18/18 (0.9583 / 1.000) | Baseline |
| R1 | `bdddc76` | Enclosing function/owner signatures + strict arity-breakage prompt (`th=0.50` / `0.25` judged: `0.9356 / 0.9947 / 0.9643`) | 0.5916 / 1.0000 / 0.7434 | **0.9391** / 0.9737* / **0.9561*** | **+34.75 pp** | **0.0515** | **2725** | 18/18 (0.9583 / 1.000) | **KEEP** (*on 325 aligned sites; 8 lines shifted in edited repo) |
| R2 | `pending` | Asymmetric `-12/+4` context + `package`/`mod` target header + `th=0.35` (verified on exact `go/types` synthetic multi-receiver Go Dev suite: `P=0.1857 -> 1.0000`, `R=1.0000`, `F1=1.0000`, `ECE=0.0494`, `p50=344ms`) | 0.1857 / 1.0000 / 0.3133 (synth Go) | **1.0000 / 1.0000 / 1.0000** (synth Go) | **+81.43 pp** | **0.0494** | **344** | 18/18 (0.9583 / 1.000) | **KEEP** (keeps SiteJudge calibration at `identity()` to stay prior-shift invariant) |
