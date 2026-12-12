# Short-prefix prediction (#356)

## Measurement

Compared 2.0.38 (`945208f`) with the index change on one Windows x64 machine,
Rust 1.96.0, using the same release dictionary for both executables.
SHA-256 `f0f37eded44fd4a5053d68ae13c91824d49702ac3dd1bf919b5e933145cacd33`.
The original 2.0.16 timing in the issue is historical. The 2.0.38 baseline
already passed the 10 ms gate here.

Build each revision with `cargo build --locked --release -p sakura-engine --bin prediction_eval`.
Run each saved executable with `--dictionary <system.dic> --report <result.json>`,
alternating the order of the two builds. Each run uses 250 warmups and
2,000 samples across the same eight prefixes. Expect p99 at most 10 ms and
zero timeouts, invalid responses or coalesced requests. All eight runs passed.

| Pair | First build | Baseline p99 (ms) | Changed p99 (ms) |
| --- | --- | ---: | ---: |
| 1 | Baseline | 8.888 | 0.350 |
| 2 | Changed | 9.143 | 0.312 |
| 3 | Baseline | 8.805 | 0.375 |
| 4 | Changed | 8.833 | 0.321 |

These are prediction worker round trips. Application rendering, Space conversion
and actual keystroke latency are outside the timing boundary. In separate
measurements, starting the prediction runtime on an already open dictionary
took 23.09–23.24 ms before and 23.38–23.83 ms after (best of seven per run).
Index construction adds one linear fold. The existing 12-byte record holds
the bound without a new allocation.

## Work and result checks

Count calls to `entry_at` and `system_surface` inside the direct system scan
only. Use the same bias (1,000) and default input support as `prediction_eval`,
with empty history and user dictionary. These measurements used separate
instrumented copies of the two scans, excluded from timings.

| Prefix | Entry reads before / after | Surface decodes before / after |
| --- | ---: | ---: |
| か | 12,432 / 426 | 12,432 / 220 |
| で | 1,515 / 319 | 1,515 / 187 |
| かん | 1,305 / 507 | 1,305 / 89 |
| かんすう | 13 / 13 | 13 / 13 |

For a broader comparison, take every distinct first character from the
242,475 indexed readings and both the first two characters and entire reading
of every 257th row (one-based). Deduplicate the prefixes. For each of the
1,740 prefixes, call `PredictionService::request_into` with biases 0, 375 and
1,000, each with repair skipped and allowed. The ordered reading, surface,
annotation, flags, right ID and system entry index matched across all 10,440
requests. These dictionary-only comparisons do not exercise personal history.

Run `prediction::tests::prefix_pruning_matches_exhaustive_ranking_across_block_boundaries`
with `sakura-engine/dev-fixtures` through the quiet test wrapper. Expect exact
agreement with exhaustive sorting and surface deduplication. This covers
late winners, ties, the IT boost, correction filtering and duplicate surfaces.
In an isolated mutation check, building the bound with zero domain bias
instead of maximum bias failed on the single-character case at bias 1,000.
The unmodified control passed.

The accuracy gate reported zero conversion, prediction and context changes.
The displayed Space selection and Enter output matched all 1,650 public
snapshot rows. The prediction test exercises the search independently of
those snapshots.

## Limits

The worker can still visit every matching row when the shortlist never fills
or the bounds cannot rule out better candidates.

## Ranking invariant

Only the ascending direct system scan can discard a tied score on index.
The block minimum must remain a lower bound under every domain bias and
completion cost. Revisit that bound if another discount is introduced.
History, user entries, repair variants and exact-reading fallback retain
their existing rules. No change to dictionary format, learning or IPC.
