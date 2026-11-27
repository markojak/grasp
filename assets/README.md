# Artwork

Animations used in the top-level README.

| File | Shows |
| --- | --- |
| `hero.gif` | A real `grasp` run on this repository, time compressed |
| `how-it-works.gif` | The three-stage pipeline in 3D |
| `claims/tokens.gif` | Tokens against Explore subagents on the same tasks |
| `claims/smaller-models.gif` | Pass-rate gain on smaller models |

## Where the claims come from

Every number traces to [BENCHMARKS.md](../BENCHMARKS.md).

- **18–25% fewer tokens than Explore subagents, same tasks** (§1, hero and tokens card): Claude
  Sonnet 5.5 5.52M → 4.13M (25.2%), GPT-5.6-Sol 25.47M → 20.77M (18.5%, shown as 18%); 9/9 tasks
  passed in both arms.
- **Smaller models do better** (§2): Claude Haiku 4.5 4/9 → 5/9 with 32% fewer tokens, GPT-5.6-Luna
  8/9 → 9/9; one task each, one run per arm.
- **Not claimed:** fewer tokens than plain search for every model (GPT-5.6-Sol was level with
  `bare`), speed against plain search (`grasp` was slower in wall time), or any lift on frontier models.

## What is illustrative

- The hero terminal is a real run (`grasp "How are candidate files discovered and ranked before the
  model scores them?" .`), condensed: the progress line is shortened, the role column and
  most of the excerpt are dropped, one of ten declaration leads is shown, and scores come from the
  same run's `--format json`.
- The 3D pipeline uses a synthetic layout, query, paths and scores at the benchmark repository's
  size; the 48 candidates and 6 returned are illustrative.
- Which squares fill in the smaller-models card is illustrative; the totals are measured.
