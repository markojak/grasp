# Artwork

Animations used in the top-level README.

| File | Shows |
| --- | --- |
| `hero.gif` | Two-beat live demo on this repository: instant zero-model-call `grasp impact request_hash --depth 2` followed by calibrated semantic search `grasp "How is the answer cache keyed?"` |
| `how-it-works.gif` | The three-stage semantic retrieval pipeline in 3D |
| `claims/tokens.gif` | Token savings on 10 hard multi-repo audits (`-87%` vs `rg + Read`) and 9 multi-file PRs (`-27%` to `-31%` vs Explore subagents) |
| `claims/frontier-lift.gif` | Pass-rate lift for frontier models on 10 hard multi-repo refactoring/impact audits (`Sonnet 5.5` `6→10/10`, `GPT-5.6-Sol` `7→9/10`) |
| `claims/completeness.gif` | Verified `v0.2.0` precision & completeness metrics (`100%` call sites, `1.00` MRR, `95.8%` must-find recall, `0.011` ECE, `0.89s` on 97k-file Linux) |
| `claims/smaller-models.gif` | Pass-rate gain on smaller models across 9 multi-file PRs (`Haiku 4.5` `4→5/9`, `GPT-5.6-Luna` `8→9/9`) |

## Where the claims come from

Every number traces directly to [BENCHMARKS.md](../BENCHMARKS.md) (`v0.2.0` release verification):

- **-87% tokens on hard multi-repo audits** (§1): `GPT-5.6-Sol` dropped from `7.05M → 0.90M` tokens (`-87.2%`, `3.0×` faster wall time `52.7 s → 17.6 s`) across 10 multi-repo refactoring/impact audits spanning 6.6k–97.4k files.
- **+40 pts / +20 pts frontier pass-rate lift on hard audits** (§1): `Claude Sonnet 5.5` rose from `6/10 → 10/10` (`+40.0 pp`, `2.05×` faster, `-30.1%` cost) and `GPT-5.6-Sol` from `7/10 → 9/10` (`+20.0 pp`, `3.0×` faster) vs `rg + Read`.
- **27–31% fewer tokens and 35–43% lower cost than Explore subagents on 9 multi-file PRs** (§2): `Sonnet 5.5` `5.52M → 4.05M` (`-26.7%` tokens, `-43.0%` cost), `GPT-5.6-Sol` `25.47M → 17.57M` (`-31.0%` tokens, `-34.5%` cost), both `9/9` passed.
- **Smaller models do better on 9 multi-file PRs** (§3): `Haiku 4.5` `4/9 → 5/9` (0 timeouts), `GPT-5.6-Luna` `8/9 → 9/9`.
- **100% call sites, 95.8% must-find recall, 1.00 MRR, 0.011 ECE, 0.89s Linux sweep** (§6–§7): `392/392` ground-truth call sites across `108/108` files (`0` FP) across 3 repositories; `0.9583` must-find recall (`16/18` @ `1.00`), `1.0000` MRR (`18/18` Rank-1 hits), `0.0106` all-18 / `0.0297` holdout 10-bin ECE, and `0.88–0.93s` multi-symbol sweeps across 97,387 Linux kernel files.

## What is illustrative

- The hero terminal shows real outputs from `grasp impact request_hash . --depth 2` and `grasp "How is the answer cache keyed?" .` on this repository, condensed to fit a 16:9 frame.
- The 3D pipeline uses a synthetic layout, query, paths, and scores at the 6,593-file benchmark scale.
- Square positions in the pass-rate grids are illustrative; the exact pass/gain totals are measured.
