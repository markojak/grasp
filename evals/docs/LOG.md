# Track B — Document Retrieval & Reranking Hill-Climb Log

Tracks every round (Dev metrics, keep/revert decision, Tier 1 replay check, failures, and any holdout access) per `goal.md`.

| Round | Commit | Change | Dev SciFact `nDCG@10` | Dev FiQA `nDCG@10` | Dev NFCorpus `nDCG@10` | Dev Macro | Dev ECE | p50/100 (ms) | Tier-1 Replay | Decision |
| --- | --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | --- | --- |
| BM25 | — | Local BM25 baseline (model-off) | 0.6067 | 0.2506 | 0.2556 | 0.3710 | — | — | — | Baseline |
