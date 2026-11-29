# Track B — Document Retrieval & Reranking Frozen Split Manifest

Frozen BEFORE any prompt, batching, chunking, or calibration tuning.
All systems (`BM25`, `bge-reranker-v2-m3`, similar-cost LLM listwise reranker, `grasp rerank --local-only`, and `grasp rerank`) score the **exact same frozen BM25 top-100 candidate pools** identified by the SHA-256 hashes below.

## 1. Development Splits (Tune Freely)

| Dataset | Official Split | Queries | Frozen BM25 Top-100 File | SHA-256 | BM25 `nDCG@10` | BM25 `R@10` | BM25 `MRR@10` |
| --- | --- | ---: | --- | --- | ---: | ---: | ---: |
| BEIR SciFact | `train` (seed=42) | 60 | `evals/docs/data/bm25_top100/scifact_train_q60_top100.jsonl` | `8b404ff95dc6c67c` | `0.6067` | `0.6889` | `0.5952` |
| BEIR FiQA-2018 | `dev` (seed=42) | 60 | `evals/docs/data/bm25_top100/fiqa_dev_q60_top100.jsonl` | `0606c4adb1e1ab6c` | `0.2506` | `0.3207` | `0.3052` |
| BEIR NFCorpus | `dev` (seed=42) | 60 | `evals/docs/data/bm25_top100/nfcorpus_dev_q60_top100.jsonl` | `b5cbbee95d3c606c` | `0.2556` | `0.1167` | `0.4996` |

## 2. Sealed Holdout Splits (Score ONLY at Baseline Round 0 & Single Final Run — NEVER Inspect Errors)

| Dataset | Official Split | Queries | Frozen BM25 Top-100 File | SHA-256 | BM25 `nDCG@10` | BM25 `R@10` | BM25 `MRR@10` |
| --- | --- | ---: | --- | --- | ---: | ---: | ---: |
| BEIR TREC-COVID | `test` (all 50) | 50 | `evals/docs/data/bm25_top100/trec-covid_test_q50_top100.jsonl` | `7d91fdda3aee2c3d` | `0.5768` | `0.0153` | `0.7745` |
| BEIR ArguAna | `test` (seed=42) | 60 | `evals/docs/data/bm25_top100/arguana_test_q60_top100.jsonl` | `67dc8de2e8fa8f27` | `0.2745` | `0.5500` | `0.1834` |
| BEIR SciDocs | `test` (seed=42) | 60 | `evals/docs/data/bm25_top100/scidocs_test_q60_top100.jsonl` | `22d096eb0b5ca3a7` | `0.1691` | `0.1708` | `0.2949` |
| BEIR NFCorpus | `test` (seed=42) | 60 | `evals/docs/data/bm25_top100/nfcorpus_test_q60_top100.jsonl` | `82802bbf46da0cf9` | `0.2475` | `0.1079` | `0.4553` |
| Private Doc Set | user-supplied (`>=50` Q) | pending | `evals/docs/private/` (drop-in JSONL: `corpus.jsonl`, `queries.jsonl`, `qrels.tsv`) | pending user upload | — | — | — |

**Macro Holdout BM25 `nDCG@10` (4 public BEIR sets):** `0.3170` (`+8.0 pts` target = `>= 0.3970`, AND strictly above BM25 on every individual holdout dataset).

## 3. Document Exploration Protocol (`grasp "<question>" <dir> --only docs` vs `rg` + Read)

- Corpus materialized as multi-section Markdown/RST/HTML/TXT documents on disk (separate Dev and Holdout corpora built from disjoint BEIR/OSS documentation sets).
- Identical neutral task instructions for both arms, zero command coaching, turn budget `>= 20`.
- Graded on: (a) gold-passage citation recall, (b) answer correctness judged by a **different model family** (Codex grading Claude answers / Claude grading Codex answers), and (c) total agent + model tokens & cost.

## 4. Holdout Integrity Policy

- Any accidental intermediate inspection of Holdout errors or scores outside Round 0 Baseline and the single Final run MUST be recorded in `evals/docs/LOG.md`, and that run is discarded.
- Document calibration (`CalibrationDomain::Docs`) is fitted strictly on Dev (`scifact/train`, `fiqa/dev`, `nfcorpus/dev`) using query-grouped CV, NEVER on Holdout.
