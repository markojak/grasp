# Artwork

Animations used in the top-level README.

| File | Shows |
| --- | --- |
| `hero.gif` | A real `grasp` run on this repository, time compressed |
| `how-it-works.gif` | The three-stage pipeline in 3D |
| `claims/cost.gif` | Cost against Explore subagents at the same pass rate |
| `claims/lift.gif` | Pass-rate gain on smaller models |

## Where the claims come from

Every number traces to [BENCHMARKS.md](../BENCHMARKS.md).

- **22–34% lower cost than Explore subagents, same pass rate** (§1): total cost (agent tokens plus
  estimated decision-model GPU time), 9/9 in both arms. Agent cost alone is 42.6% (Claude Sonnet 5.5)
  and 26.5% (GPT-5.6-Sol) lower.
- **Smaller models pass more tasks** (§2): Claude Haiku 4.5 4/9 → 5/9, GPT-5.6-Luna 8/9 → 9/9; one
  task each, one run per arm.
- **Local pass under 0.85 s** (§3, hero and pipeline): 809–814 ms across 6,593 files in a
  zero-network replay.
- **Not claimed:** speed against plain search (`grasp` was slower in wall time), or any lift on
  frontier models.

## What is illustrative

- The hero terminal is a real run (`grasp "How are candidate files discovered and ranked before the
  model scores them?" .`), condensed: the first excerpt is cut to four lines, two of ten
  declaration leads are shown, and scores come from the same run's `--format json`.
- The 3D pipeline uses a synthetic layout, query, paths and scores at the benchmark repository's
  size; the "about 50 candidates" and "6 returned" counts are illustrative.
- Which squares fill in the pass-rate card is illustrative; the totals are measured.
