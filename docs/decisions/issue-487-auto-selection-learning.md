# Issue #487: An accepted retype selection rejects nothing

## Decision

R1 ([Issue #481](issue-481-retype-skip.md)) chooses the first selection of a
conversion that retypes an erased commit, and avoids the erased surfaces. When
the user commits that selection without changing the conversion, the engine
chose the surface, not the user. The user may not have noticed the change at
all: in the recorded history, the unnoticed cases followed a Backspace run that
started in the next word's composition and went on into the previous commit.

Such a commit (option A of the Issue):

- records no #305 correction: no tombstone, and no learning in the erased
  commit's left context;
- is learned as an ordinary commit in the context it was typed in;
- still enters the correction trail with the erased surfaces carried, so R1
  and a later deliberate correction behave as before. If the user then erases
  it and retypes another surface, that commit rejects the accepted surface
  through the ordinary #305 path.

A change to the conversion makes the commit the user's choice again, and #305
applies unchanged. A change is a different candidate selection, a segment
transform (F6-F10, including clearing or restoring one), a segment resize, new
segments, or a new conversion. Moving the selection away and back counts as a
change. Moving focus between segments does not, because it changes no text.

The session remembers the hash and byte length of the surface R1 selected,
normalized exactly as the commit path spells it. Every change above, and the
end of the conversion, forgets it. `record_learning` drops the correction when
the committed surface matches what is remembered. Rendering writes the shown
selection back unchanged, so only a different selection value forgets it.

Not adopted:

- Option B (not learning the accepted commit at all) is measured below as the
  alternative.
- Option C (opening the candidate window when R1 changed the selection) changes
  what #481 shows and needs a separate owner decision. It is not part of this
  change.

## Pre-registered measurement

Recorded before the measurement was run.

- Tool: `learning-replay` (`tools/conversion-eval`). It now replays correction
  learning three ways from the same input: as 2.0.35 shipped it (`previous`),
  with option A (`after`, the shipping replay), and with option B
  (`alternative_b`).
- An auto commit in the replay meets all of these conditions:
  - The conversion was started by `convert` on engine 2.0.34 or later.
  - R1 is active for the reading on the replay's trail.
  - No key changed the converted text before the commit.
  - The committed surface equals the first candidate the history recorded.
- Choosing between A and B: choose A, unless B's (gain - harm) against 2.0.35
  is larger.
- Release condition: for the chosen option, (harm - gain) against 2.0.35 must
  be at most S. S is the number of auto commits whose 2.0.35 correction a
  later action applied rather than discarded.
  - Why: a skipped tombstone costs at most one deliberate correction later,
    after which #305 learns as before. A wrong tombstone reinforces itself.
    One observed case learned the wrong surface 5 times and was then committed
    3 more times without correction.
  - The replay counts an unnoticed wrong commit as the user's final choice, so
    the harm count also includes exactly the cases this change fixes. The bound
    is therefore conservative.
- The existing #305 fidelity floor (80 %) still applies.
- `accuracy-gate --check` must report no changed rows, because this change
  touches learning only.
- If any of these conditions fails, the change is not released and the result
  is reported to the owner.

## Evidence (counts only)

The developer input history is private, so this section records counts only.
To be completed from the measurement.
