# Space selection and partial retyping (#502, #505)

## Decision criteria before comparing alternatives

Keep the shipping correction rules unchanged unless a subsequent, independent
choice provides evidence for the original reading and left context. Evaluate
the first subsequent Space conversion only. Require a unique match at a
recorded segment boundary in the replay, a matching shipping selection,
an explicit change on the follow-up, and no intervening automatic retype.
Without a confirmed choice, report insufficient evidence. Never treat the
edited suffix as the reading of the full word.

Compare two offline alternatives against the shipping selection. Temporarily
ignore the old preference for the full reading, or select the reconstructed
candidate only after an explicit change to the suffix. Count improvements,
regressions and cases where both choices miss separately. Require at least
10 improvements, improvements at least five times regressions, and no
regressions on protected controls before considering a product change.
Passing this screen would still require host-side evidence of the remaining
text and tests of staging, undo, isolation and persistence. No private text
or profile exports belong in this report.

For conversion changes require the authored targets to select and commit
the intended spelling, no worse existing accuracy rows, and a comparison
against the same retained history with learning enabled.

## Reproduction

Use the same evaluation code with each engine and matching dictionary. The
control uses core and engine from `0b9d389` and the installed 2.0.37 dictionary
whose SHA-256 matches the build report at that revision. The trial uses the
updated core and the dictionary in the updated build report. Use the same
private exports for both runs. Set the initial version from installation
evidence for the retained window. Keep the default counts-only output.

```text
learning-replay --history <history.tsv> --learning <learning.tsv> --initial-engine 2.0.36 --dictionary <system.dic>
accuracy-gate --dictionary <system.dic> --check
```

The audit counts a normal-scope conversion from the `convert` action through
a same-reading commit. Cancellation breaks the link. The original `shown-*`
series still includes other transitions. A potential retype begins within
3 seconds with a plain or Shift unconsumed Backspace and completes within
15 seconds of the original commit. The replacement must survive until a
later commit. A repeat, further erase, undo or an interrupted trace cannot
confirm it. These windows apply only to the offline experiment.

## Initial paired results

These historical results describe the first revision, with dictionary
hash prefix `6d6f067b5c02`. The follow-up below uses a different dictionary.

Both runs reproduced their respective results on a second pass over the
same 11 days. This export includes ten more Space commits than the original
Issue sample. It contains 17,638 commits and 8,220 conversions under the
broader definition. Of 8,059 Space commits, 290 differed from the first
display. In 242 of those cases the commit ranked 2–5 in the core list.

| Measure | Control | Trial |
| --- | ---: | ---: |
| Learned selection matches recorded first display | 7,977 | 7,965 |
| Learned selection matches immediate commit | 7,704 | 7,694 |
| Matches among the 290 changed selections | 3 | 4 |
| Confirmed whole / partial retype patterns | 46 / 13 | 46 / 13 |
| Partial edits aligned to a replayed segment boundary | 8 | 7 |
| Independent follow-ups in the same session and context | 0 | 0 |

The two engines chose different surfaces 12 times. One newly matched an
explicitly changed commit. Eleven stopped matching an unchanged initial
selection (six approximate quantities, three endings, one monetary compound
and one year). Six of the eleven had an idle Backspace in the next 16 key
or commit records before another same-session commit. This weak signal does
not establish what the host deleted. The other five have no such evidence.
There is a net loss of ten historical matches. Intent is unresolved, and
the replay omits caches, user dictionaries, reranking and host edits.
Neither partial-learning alternative had a scorable follow-up. Keep the
shipping correction trail, learning and kana-selection policy unchanged.

## Initial dictionary and engine checks

With `SAKURA_SYSTEM_DIC` set to the rebuilt dictionary, run the ignored
`issue_505` tests in `shipped_dictionary_ranking` with `dev-fixtures`
through `ci/run-test-quiet.ps1`. The 43 authored readings cover the six
#503 examples, other units, exact amounts, years, compounds, endings and
controls. All pass at core rank one, Space selection and Enter commit.
25 core leaders changed and 18 stayed the same. One former leader, the
incorrect 数重億円の予算, fell out of the 18 returned alternatives. Registered
words and both system spellings in the two user dictionary controls remain
available. The year control retains ASCII, full-width and kanji forms.

The fixed corpus gains four strict and four lenient matches on the same
four conversions (1,419 strict and 1,488 lenient of 1,650). One of 1,605
prediction words gains full-reading rank one and half-reading top nine.
No conversion, prediction or committed-context row worsens. The dictionary
grows by 1,288 bytes. Search and candidate limits are unchanged.

An additional sweep of 448 typed-year inputs changed 80 leaders across
16 digit strings and five target endings. It left all 4,388 dictionary
readings ending in ね or よ unchanged. On the 43 authored inputs, with
limit 768, IT bias on, five warmups and 35 repeats, the largest per-input
core p95 was 8.68 ms in the control and 1.56 ms in the trial. Maximum
pushed states increased from 4,877 to 6,635. This is a local search
measurement. It excludes IPC, the host, rendering and user learning.
Measure real key latency separately with the new receive boundary (#504).

## Follow-up after the year and quantity review

The control for this comparison is the first revision above. The final
dictionary has SHA-256 prefix `f0f37eded44f`. A repeated build produced
identical bytes. No retained history was re-exported for this follow-up.

Run the same ignored `issue_505` tests against the new dictionary. The
expanded fixture has 113 readings, including controls for the particle に,
school terms, manufactured goods, 仕様書, 使用する and station names. With
fresh in-memory learning, all 113 match at rank one, immediately after
Space, and at Enter. The control had 63 core leaders matching this set.
An independent fixture learns the split spelling of しぶとい and verifies
that its explicit preference still wins. Three user dictionary controls
retain both alternatives.

| Extra sweep at limit 768 with IT bias | Initial top matches | Updated top matches |
| --- | ---: | ---: |
| 28 spoken coefficients with 万円, 億円, 兆円 or 万人 | 10 / 112 | 112 / 112 |
| 1–12 with eight grade or course continuations | 36 / 96 | 96 / 96 |
| Seven four-digit years with four manufactured products | 0 / 28 | 28 / 28 |

The sweep tests composition on constructed inputs. Some cases overlap the
fixture. Coefficients were multiples of 10, 100 and 1,000 up to nine of each,
plus the explicit 一千 reading. The eight continuations were 年生, 年生の教室,
年生だ, 年生向け, 年生用, 年生の大学生, 年制大学 and 年制の専門学校.
These readings test the chosen interpretation. Unseen contexts can be
ambiguous, particularly a school name following a grade or に before 十.

The follow-up adds two strict matches and one accepted variant to the
fixed corpus (1,421 strict and 1,491 lenient of 1,650). Prediction and
committed context retain the previous scores. With the same sweep settings
as above, the largest per-reading core p95 across the 113 inputs was
2.41 ms in the control and 2.04 ms in the trial on this machine. Maximum
states pushed remained 6,635. These timings exclude host and IPC work.

For a similar failure, check `NumericSpan::year_suffix` and
`NumericSpan::scaled_quantity` for reading boundaries. The lattice prices
existing course entries and the numeral synthesizer supplies missing forms.
The overlay in `data/conversion-priorities.tsv` handles monetary nouns and
collocations. If the top surface is correct but Space selects a split,
check `preferred_candidate_index` and the #448 decision first.

## 2.0.38 release comparison (#502–#508)

Run the same `space_accuracy` fixture against the release control and the
trial. Use the matched dictionary for each build. All 1,650 readings must
reach Space without an early commit, then Enter without leftover text.
The acceptance criteria are no new misses, no lost accepted variants and
preservation of the three kana-to-kanji gains in #508. For the partial-edit
experiment the independent follow-up rule above still applies.

| Strict / accepted including variants | 2.0.37 | 2.0.38 candidate |
| --- | ---: | ---: |
| Core leader | 1,415 / 1,484 | 1,421 / 1,491 |
| First Space | 1,412 / 1,484 | 1,424 / 1,497 |
| Enter | 1,412 / 1,484 | 1,424 / 1,497 |

There were 13 improvements, no regressions and no other changed Space rows.
The seven new core matches are a1-024, a1-166, a2-171, a5-085, a5-088,
a5-118 and a6-043. The missing local candidate fix restores a5-106.
Comparing the trial with and without #508 changes only a1-079, a1-225,
a4-132, a4-142 and a7-096, all to strict matches. On the candidate, the
remaining eleven differences between core and Space comprise six gains,
three accepted variants and two misses on both sides. Space and Enter
agree on every row. These are clean engine sessions, not a TSF host test.

A new paired replay used the same 11 days of retained history for both
engines and the same evaluation source. Each run was repeated twice with
identical counts. Among 8,280 Space conversions there were 297 immediate
selection changes, including 247 with the committed spelling in positions
2 through 5. The control matched 7,914 recorded commits and the trial
matched 7,902. Within the 297 changed selections, matches rose from 3 to 4.
The trial with and without #508 produced identical aggregate replay counts.
The replay observes a learned choice on the full candidate list. It cannot
measure the segment projection fix, unrecorded edits or user intent.
In particular the loss of 12 historical matches precludes a claim that the
public corpus gain translates to an overall improvement on real input.

Both engines counted 48 whole and 13 partial retypes. Eight control and
seven trial partial edits aligned to a segment boundary. Neither had an
independent follow-up. Neither learning intervention qualifies. No changes
to the correction store or the treatment of partial retypes are shipped.
The context and cross-reading experiments from #471 and #498 remain stopped.
