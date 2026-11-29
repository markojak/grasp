# Track A — Code Recall + Model-Judged Precision Hill-Climb Log

Tracks every round (Dev compiler-verified site-judgment metrics, keep/revert decision, Tier 1 replay non-regression check, failures, and any holdout access) per `goal.md`.

| Round | Commit | Change | Dev Local P / R / F1 | Dev Model P / R / F1 | Precision Lift | Dev ECE | p50 (ms) | Tier-1 Replay | Decision |
| --- | --- | --- | --- | --- | ---: | ---: | ---: | --- | --- |
| Local-Only | — | Deterministic `--local-only` baseline (0 model calls) | 0.5916 / 1.0000 / 0.7434 | — | — | — | — | — | Baseline |
