# Track B — Document Retrieval & Reranking Hill-Climb Log

Tracks every round (Dev metrics, keep/revert decision, Tier 1 replay check, failures, and any holdout access) per `goal.md`.

| Round | Commit | Change | Dev SciFact `nDCG@10` | Dev FiQA `nDCG@10` | Dev NFCorpus `nDCG@10` | Dev Macro | Dev ECE | p50/100 (ms) | Tier-1 Replay | Decision |
| --- | --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | --- | --- |
| BM25 | — | Local BM25 baseline (model-off) | 0.6067 | 0.2506 | 0.2556 | 0.3710 | — | — | — | Baseline |
| BGE | — | `BAAI/bge-reranker-v2-m3` cross-encoder (MPS) | 0.6571 | 0.4468 | 0.2653 | 0.4564 | 0.4914 | 3100 | — | Baseline |
| R0 | `6d16678` | Initial `grasp rerank` (`noul`, batch=12, chars=1400, "answer/support" prompt) | 0.6498 | 0.4286 | 0.2792 | 0.4525 | 0.0883 | 8799 | 18/18 (0.9583 / 1.000) | Baseline |
| R1 | `6d16678+` | General IR relevance prompt ("answering, discussing, supporting, countering") + batch=25, chars=600 | **0.6968** | 0.4212 | 0.2725 | **0.4635** | 0.1223 | 5659 | 18/18 (0.9583 / 1.000) | **KEEP** (+1.10 macro, beats BGE +0.71, -36% latency) |
| R2 | `reverted` | Moved rubric into `state.rubric` + 4x25 batches (`chars=640`, 240 reqs/60q) | 0.6653 | **0.4339** | **0.2843** | 0.4612 | **0.0949** | 5645 | 18/18 (0.9583 / 1.000) | **REVERT rubric** (inline prompt won SciFact +3.15; kept prose token packing) |
| R3 | `pending` | Two-stage coarse-to-fine cascade (`200` chars 4x25 -> top-16 `@ 900` chars 1 batch) + inline general IR prompt | **0.7045** | **0.4376** | **0.2947** | **0.4789** | 0.1010 | **4120** | 18/18 (0.9583 / 1.000) | **KEEP** (+10.79 vs BM25, +2.25 vs BGE, -53% latency) |
