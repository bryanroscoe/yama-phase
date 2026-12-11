# Performance baseline acceptance, 5 December 2026

Accepted by the coordinator for the 2026-12-05 upstream sync (onto upstream
`064a520817`, v0.141.0) on Bryan's standing instruction to move work to merge.
The cause is not yet attributed to a fork commit; attributing it is a follow-up.

The one counter over the gate's band against upstream's baseline:

| Counter | Upstream baseline | Limit (1.05x + 64) | Fork stack |
| --- | ---: | ---: | ---: |
| `layers_full_eval` | 4,936 | 5,246 | 5,287 |

The same counter was over the band, and accepted, for the fork stack on
1 November 2026 (`perf-baseline-acceptance-2026-11-01.md`). Scoping the fork's
board-aware layer-4 dependency to layer 4 did not change it, so it is not that
commit's cost. The paired-seed AI gate passes on the same head.

## Evidence

- Repro run [47570157184](https://github.com/bryanroscoe/yama-phase/actions/runs/47570157184)
  (`workflow_dispatch`, `perf_repro=true`) on source `e1043e9405dc1fce2599d0ccf943bdb31d3bfed8`:
  25 validation runs, 0 over-margin counters of 45, cold `server-release` build
  769 s, slowest run 38 s; budget 769 + 2.5 x 38 = 864 < 1500 s.
- Rust `1.102.0-nightly (65ce8611f 2026-11-18)`, Linux x86-64; card data
  SHA-256 `2ee5f7ba242612bc65e512bab0e9750e812bdf451ce5f5a821a2321efab27b69`.
- The committed baseline is that run's `candidate-baseline.json`, byte for byte.
  The decision-cost gate on head `98a84e9c2d` (which differs from the repro head
  only in scoping the layer-4 dependency) measured all 45 counters equal to it.

The gate contract is unchanged (schema, scenarios, seed, action cap, samples,
band, margin and budget).
