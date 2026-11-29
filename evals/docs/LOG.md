# Track B — Document Retrieval & Reranking Hill-Climb Log

Tracks every round (Dev metrics, keep/revert decision, Tier 1 replay check, failures, and any holdout access) per `goal.md`.

| Round | Commit | Change | Dev SciFact `nDCG@10` | Dev FiQA `nDCG@10` | Dev NFCorpus `nDCG@10` | Dev Macro | Dev ECE | p50/100 (ms) | Tier-1 Replay | Decision |
| --- | --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | --- | --- |
| BM25 | — | Local BM25 baseline (model-off) | 0.6067 | 0.2506 | 0.2556 | 0.3710 | — | — | — | Baseline |
| BGE | — | `BAAI/bge-reranker-v2-m3` cross-encoder (MPS) | 0.6571 | 0.4468 | 0.2653 | 0.4564 | 0.4914 | 3100 | — | Baseline |
| R0 | `6d16678` | Initial `grasp rerank` (`noul`, batch=12, chars=1400, "answer/support" prompt) | 0.6498 | 0.4286 | 0.2792 | 0.4525 | 0.0883 | 8799 | 18/18 (0.9583 / 1.000) | Baseline |
| R1 | `6d16678+` | General IR relevance prompt ("answering, discussing, supporting, countering") + batch=25, chars=600 | **0.6968** | 0.4212 | 0.2725 | **0.4635** | 0.1223 | 5659 | 18/18 (0.9583 / 1.000) | **KEEP** (+1.10 macro, beats BGE +0.71, -36% latency) |
| R2 | `reverted` | Moved rubric into `state.rubric` + 4x25 batches (`chars=640`, 240 reqs/60q) | 0.6653 | **0.4339** | **0.2843** | 0.4612 | **0.0949** | 5645 | 18/18 (0.9583 / 1.000) | **REVERT rubric** (inline prompt won SciFact +3.15; kept prose token packing) |
| R3 | `bdddc76` | Two-stage coarse-to-fine cascade (`200` chars 4x25 -> top-16 `@ 900` chars 1 batch) + inline general IR prompt | **0.7045** | **0.4376** | **0.2947** | **0.4789** | 0.1010 | 4120 | 18/18 (0.9583 / 1.000) | **KEEP** (+10.79 vs BM25, +2.25 vs BGE, -53% latency) |
| R4 | `bdddc76+` | Concise Pass-1 (`130c`, 10-tok q) -> Deep Pass-2 (`top-14 @ 750c`) | 0.7005 | 0.4316 | 0.2868 | 0.4730 | **0.0897** | **3129** (FiQA 2696) | 18/18 (0.9583 / 1.000) | **KEEP** (-24% latency, beats BGE +1.66, $0.019/1k) |
| R5 | `reverted` | Unified prompt + `105c -> top-12 @ 600c` | **0.7098** | 0.4129 | 0.2736 | 0.4654 | 0.0988 | 3038 (FiQA 2609) | 18/18 (0.9583 / 1.000) | **REVERT** (105c starved title-less passages on FiQA -1.87; inspired adaptive title+text budget!) |
| R6 | `reverted` | Adaptive `title+text=165c` + "counter" wording in Pass-1 -> top-14 @ 700c | 0.7053 | 0.4014 | 0.2767 | 0.4611 | 0.1083 | 3173 | 18/18 (0.9583 / 1.000) | **REVERT** ("counter" in Pass-1 hurt FiQA -3.02 vs clean Pass-1 in R4!) |
| R7 | `bdddc76+` | Clean Pass-1 (`115c`, 10-tok q) -> Deep Pass-2 (`top-12 @ 700c`) | 0.6925 | 0.4172 | 0.2820 | 0.4639 | 0.0899 | **2857** (2476–2958) | 18/18 (0.9583 / 1.000) | **KEEP** (ALL 3 datasets <= 3.0s wall p50! Beats BGE +0.75, $0.017/1k) |
| R8 | `pending` | Clean Pass-1 + combined `180c` adaptive title+text budget -> Deep Pass-2 (`top-12 @ 700c`) | **0.7001** | **0.4417** | **0.2812** | **0.4743** | 0.0937 | **2915** (2885–2947) | 18/18 (0.9583 / 1.000) | **KEEP** (+10.33 vs BM25, +1.79 vs BGE, ALL 3 <= 3.0s wall, $0.018/1k) |
| R9 | `pending` | Wire Dev-only 5-fold CV Bayesian-shrinkage Beta calibration (`l2=0.05`: `a=1.0604, b=0.7571, c=-1.5760`) strictly to `(SystemOne, 12b, Docs)` | **0.7001** | **0.4417** | **0.2812** | **0.4743** | **0.0162** (CV OOF) | **2915** | 18/18 (0.9583 / 1.000) | **KEEP** (strictly monotonic, -82.7% Dev ECE, zero ranking change) |
