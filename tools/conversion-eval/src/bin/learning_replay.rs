//! Replays the developer input history against the engine's learning, once
//! as the engine before #305 and once with correction learning, and reports
//! how often each puts the user's final choice first.
//!
//! #487 adds two more replays of correction learning that differ only in a
//! commit accepting R1's (#481) first selection unchanged: `previous` lets it
//! reject the erased surfaces as 2.0.35 did, and `alternative B` does not
//! learn it at all. The shipping replay (`after`) learns it without rejecting
//! anything (option A of #487).
//!
//! Inputs are the plaintext exports of `sakura_settings history export` and
//! `sakura_settings learning export`, plus a built `system.dic`. Learning
//! older than the first history day seeds both replays; every later commit is
//! learned again from the history, so the replay never sees its own future.
//!
//! The replay uses the engine's own correction trail, staged learning, ranking
//! and first-candidate choice (`sakura-engine` feature `replay-eval`). The
//! conversion cache, the reranker, the user dictionary and host events the
//! history does not record (caret moves, document resets) are not replayed.
//!
//! `shown-*` is the real-usage acceptance figure of #498: how often the first
//! row the product showed, as the history recorded it, was the committed
//! surface, and where the committed surface ranks among the lattice
//! candidates when it was not. Only commits that followed a conversion count.
//!
//! The report holds counts only. `--examples` adds the readings and surfaces
//! of the differing conversions for local inspection; never publish them.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use sakura_core::{ConversionOptions, Converter, Dictionary};
use sakura_engine::replay_eval::{ReplayCommit, ReplayLearning, ReplayTrail};

#[path = "learning_replay/feedback.rs"]
mod feedback;
#[path = "learning_replay/space.rs"]
mod space;

/// `KeyCode::Backspace` as the history records it.
const KEY_BACKSPACE: u16 = 5;
const MODIFIER_CTRL: u8 = 0x02;
const MODIFIER_ALT: u8 = 0x04;
/// `state_code` in the engine's dispatcher.
const STATE_IDLE: u8 = 0;
const STATE_COMPOSING: u8 = 1;
const STATE_CONVERTING: u8 = 2;
const STATE_PREDICTING: u8 = 3;
const DAY_MS: u64 = 86_400_000;
/// The first engine whose history records the conversion's first candidate
/// the way this replay reads it.
const FIDELITY_SINCE: (u32, u32, u32) = (2, 0, 13);
/// The first engine whose conversions R1 (#481) selected: only there is the
/// recorded first candidate R1's choice.
const R1_SINCE: (u32, u32, u32) = (2, 0, 34);
/// Columns of one history row (`history_present.rs`).
const HISTORY_COLUMNS: usize = 40;
const RELEASE_FIDELITY_PERCENT: u64 = 80;
/// Lattice candidates searched for the rank of a missed commit.
const RANKED_CANDIDATES: usize = 30;

struct Options {
    history: PathBuf,
    learning: PathBuf,
    dictionary: PathBuf,
    examples: bool,
    /// The engine of the rows before the first `engine` row. The history
    /// records the engine only when its service starts, so a retained window
    /// can begin long after the last such row.
    initial_engine: Option<(u32, u32, u32)>,
}

fn main() {
    let result = parse_options(std::env::args_os().skip(1)).and_then(|options| {
        let history = read_text(&options.history)?;
        let learning = read_text(&options.learning)?;
        let dictionary_bytes = std::fs::read(&options.dictionary)
            .map_err(|error| format!("{}: {error}", options.dictionary.display()))?;
        let dictionary = Dictionary::parse(&dictionary_bytes)
            .map_err(|error| format!("{}: {error:?}", options.dictionary.display()))?;
        let rows = parse_history(&history)?;
        let records = parse_learning(&learning)?;
        let replay = replay(&dictionary, &rows, &records, options.initial_engine)?;
        print!("{}", replay.report());
        if options.examples {
            eprintln!("# examples are personal input: never publish them");
            print!("{}", replay.examples());
        }
        Ok(())
    });
    if let Err(error) = result {
        eprintln!("learning-replay: {error}");
        std::process::exit(2);
    }
}

fn parse_options(args: impl Iterator<Item = std::ffi::OsString>) -> Result<Options, String> {
    let mut history = None;
    let mut learning = None;
    let mut dictionary = None;
    let mut examples = false;
    let mut initial_engine = None;
    let mut args = args.peekable();
    while let Some(argument) = args.next() {
        let Some(name) = argument.to_str() else {
            return Err("arguments must be valid Unicode".to_owned());
        };
        if matches!(name, "--help" | "-h") {
            println!(
                "Usage: learning-replay --history FILE --learning FILE --dictionary FILE [--initial-engine X.Y.Z] [--examples]"
            );
            std::process::exit(0);
        }
        if name == "--examples" {
            examples = true;
            continue;
        }
        let value = args
            .next()
            .ok_or_else(|| format!("{name} requires a value"))?
            .into_string()
            .map_err(|_| format!("{name} value must be valid Unicode"))?;
        if name == "--initial-engine" {
            let version = parse_version(&value)
                .ok_or_else(|| format!("{name} must be a version like 2.0.34"))?;
            if initial_engine.replace(version).is_some() {
                return Err(format!("{name} was specified more than once"));
            }
            continue;
        }
        let slot = match name {
            "--history" => &mut history,
            "--learning" => &mut learning,
            "--dictionary" => &mut dictionary,
            _ => return Err(format!("unknown argument '{name}'")),
        };
        if slot.replace(PathBuf::from(value)).is_some() {
            return Err(format!("{name} was specified more than once"));
        }
    }
    Ok(Options {
        history: history.ok_or("--history is required")?,
        learning: learning.ok_or("--learning is required")?,
        dictionary: dictionary.ok_or("--dictionary is required")?,
        examples,
        initial_engine,
    })
}

fn read_text(path: &std::path::Path) -> Result<String, String> {
    std::fs::read_to_string(path).map_err(|error| format!("{}: {error}", path.display()))
}

/// Reverses `history_present::escape` and the learning export's escaping.
fn unescape(field: &str) -> String {
    let mut output = String::with_capacity(field.len());
    let mut chars = field.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            output.push(c);
            continue;
        }
        match chars.next() {
            Some('t') => output.push('\t'),
            Some('r') => output.push('\r'),
            Some('n') => output.push('\n'),
            Some(other) => output.push(other),
            None => output.push('\\'),
        }
    }
    output
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct KeyRow {
    key_code: u16,
    repeat: bool,
    modifiers: u8,
    consumed: bool,
    state_before: u8,
    state_after: u8,
    preedit_before: String,
    preedit_after: String,
    delete_before: u16,
    action: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct CommitRow {
    reading: String,
    surface: String,
    left_context: u16,
    right_context: u16,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Event {
    Key(KeyRow),
    Commit(CommitRow),
    AiText,
    Engine(Option<(u32, u32, u32)>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct HistoryRow {
    sequence: u64,
    timestamp_ms: u64,
    day: u32,
    session: u64,
    scope: String,
    event: Event,
}

fn number<T: std::str::FromStr>(fields: &[String], index: usize, line: usize) -> Result<T, String> {
    fields[index]
        .parse()
        .map_err(|_| format!("history line {line}: column {index} is not a number"))
}

fn flag(fields: &[String], index: usize, line: usize) -> Result<bool, String> {
    match fields[index].as_str() {
        "true" => Ok(true),
        "false" => Ok(false),
        _ => Err(format!(
            "history line {line}: column {index} is not a boolean"
        )),
    }
}

fn parse_version(text: &str) -> Option<(u32, u32, u32)> {
    let mut parts = text.split('.').map(str::parse::<u32>);
    let version = (
        parts.next()?.ok()?,
        parts.next()?.ok()?,
        parts.next()?.ok()?,
    );
    parts.next().is_none().then_some(version)
}

fn parse_history(text: &str) -> Result<Vec<HistoryRow>, String> {
    let mut rows = Vec::new();
    for (index, line) in text.lines().enumerate() {
        let line_number = index + 1;
        if line.is_empty() || line.starts_with('#') || line.starts_with("kind\t") {
            continue;
        }
        let fields: Vec<String> = line.split('\t').map(unescape).collect();
        if fields.len() < HISTORY_COLUMNS {
            return Err(format!(
                "history line {line_number}: {} columns, expected at least {HISTORY_COLUMNS}",
                fields.len()
            ));
        }
        let timestamp_ms: u64 = number(&fields, 2, line_number)?;
        let event = match fields[0].as_str() {
            "diag" => continue,
            "key" => Event::Key(KeyRow {
                key_code: number(&fields, 5, line_number)?,
                repeat: flag(&fields, 8, line_number)?,
                modifiers: number(&fields, 7, line_number)?,
                consumed: flag(&fields, 9, line_number)?,
                state_before: number(&fields, 10, line_number)?,
                state_after: number(&fields, 11, line_number)?,
                preedit_before: fields[14].clone(),
                preedit_after: fields[15].clone(),
                delete_before: number(&fields, 17, line_number)?,
                action: fields[19].clone(),
            }),
            "commit" => Event::Commit(CommitRow {
                reading: fields[21].clone(),
                surface: fields[22].clone(),
                left_context: number(&fields, 23, line_number)?,
                right_context: number(&fields, 24, line_number)?,
            }),
            "ai-text" => Event::AiText,
            "engine" => Event::Engine(parse_version(&fields[38])),
            other => {
                return Err(format!(
                    "history line {line_number}: unknown kind '{other}'"
                ))
            }
        };
        rows.push(HistoryRow {
            sequence: number(&fields, 1, line_number)?,
            timestamp_ms,
            day: u32::try_from(timestamp_ms / DAY_MS).unwrap_or(u32::MAX),
            session: number(&fields, 3, line_number)?,
            scope: fields[4].clone(),
            event,
        });
    }
    rows.sort_by_key(|row| row.sequence);
    Ok(rows)
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct LearningRow {
    sequence: u64,
    day: u32,
    left_context: u16,
    right_context: u16,
    reading: String,
    surface: String,
    rejection: bool,
}

fn parse_learning(text: &str) -> Result<Vec<LearningRow>, String> {
    let mut rows = Vec::new();
    for (index, line) in text.lines().enumerate() {
        let line_number = index + 1;
        let (rejection, body) = match line.strip_prefix("#reject\t") {
            Some(body) => (true, body),
            None if line.is_empty() || line.starts_with('#') || line.starts_with("sequence\t") => {
                continue;
            }
            None => (false, line),
        };
        let fields: Vec<String> = body.split('\t').map(unescape).collect();
        if fields.len() != 6 {
            return Err(format!(
                "learning line {line_number}: {} columns, expected 6",
                fields.len()
            ));
        }
        let parse = |index: usize| {
            fields[index]
                .parse::<u64>()
                .map_err(|_| format!("learning line {line_number}: column {index} is not a number"))
        };
        let narrow = |value: u64, index: usize| {
            u16::try_from(value)
                .map_err(|_| format!("learning line {line_number}: column {index} is out of range"))
        };
        rows.push(LearningRow {
            sequence: parse(0)?,
            day: u32::try_from(parse(1)?)
                .map_err(|_| format!("learning line {line_number}: day is out of range"))?,
            left_context: narrow(parse(2)?, 2)?,
            right_context: narrow(parse(3)?, 3)?,
            reading: fields[4].clone(),
            surface: fields[5].clone(),
            rejection,
        });
    }
    rows.sort_by_key(|row| row.sequence);
    Ok(rows)
}

/// The first candidate one replay selected for a conversion.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Choice {
    surface: String,
    learned: bool,
}

/// One conversion the user committed, judged after the whole replay.
#[derive(Debug, Clone)]
struct Conversion {
    reading: String,
    committed: String,
    /// The committed surface, or the surface a later correction retyped.
    final_choice: String,
    before: Choice,
    after: Choice,
    r1: Choice,
    /// Correction learning as 2.0.35 shipped it (#487 comparison).
    previous: Choice,
    /// #487 option B: an accepted auto selection is not learned at all.
    alternative_b: Choice,
    /// The first row the product showed, from the history itself.
    shown: String,
    /// Position of the committed surface among the lattice candidates.
    lattice_rank: Option<usize>,
}

#[derive(Debug, Clone)]
struct PendingConversion {
    reading: String,
    first_candidate: String,
    engine: Option<(u32, u32, u32)>,
    r1_eligible: bool,
    /// A key changed the converted text before the commit (#487).
    moved: bool,
}

#[derive(Debug, Default)]
struct SessionReplay {
    space: space::Session,
    trail: ReplayTrail,
    scope: String,
    last_commit: Option<String>,
    pending: Option<PendingConversion>,
    transformed: bool,
    /// Indices into `Replay::conversions` of this session, oldest first.
    conversions: Vec<usize>,
}

#[derive(Debug, Default)]
struct Replay {
    feedback: feedback::Counts,
    space: space::Audit,
    history_rows: usize,
    history_days: usize,
    seeded: usize,
    seeded_rejections: usize,
    commits: usize,
    same_surface_retypes: usize,
    corrections: usize,
    /// Commits that accepted R1's first selection unchanged (#487).
    auto_commits: usize,
    /// Of those, commits whose correction 2.0.35 staged, and how many of
    /// those staged records a later action applied rather than discarded.
    auto_corrections: usize,
    auto_corrections_applied: usize,
    fidelity_conversions: usize,
    fidelity_matches: usize,
    conversions: Vec<Conversion>,
}

fn replay(
    dictionary: &Dictionary<'_>,
    rows: &[HistoryRow],
    learning: &[LearningRow],
    initial_engine: Option<(u32, u32, u32)>,
) -> Result<Replay, String> {
    let mut result = Replay {
        feedback: feedback::measure(rows, learning),
        history_rows: rows.len(),
        ..Replay::default()
    };
    let Some(first_day) = rows.iter().map(|row| row.day).min() else {
        return Ok(result);
    };
    result.history_days = rows
        .iter()
        .map(|row| row.day)
        .collect::<std::collections::BTreeSet<_>>()
        .len();
    let before = ReplayLearning::new(false, dictionary);
    let after = ReplayLearning::new(true, dictionary);
    let previous = ReplayLearning::new(true, dictionary);
    let alternative_b = ReplayLearning::new(true, dictionary);
    let replays = [&before, &after, &previous, &alternative_b];
    for record in learning.iter().filter(|record| record.day < first_day) {
        for replay in replays {
            replay.set_day(record.day);
            if record.rejection {
                replay.seed_rejection(
                    &record.reading,
                    &record.surface,
                    record.left_context,
                    record.right_context,
                );
            } else {
                replay.seed(
                    &record.reading,
                    &record.surface,
                    record.left_context,
                    record.right_context,
                );
            }
        }
        if record.rejection {
            result.seeded_rejections += 1;
        } else {
            result.seeded += 1;
        }
    }

    let mut converter = Converter::new();
    let mut sessions = BTreeMap::<u64, SessionReplay>::new();
    let unlearned = ReplayLearning::new(false, dictionary);
    // Owners whose staged record is an auto commit's correction (2.0.35).
    let mut staged_auto_corrections = BTreeSet::<u64>::new();
    let mut engine = initial_engine;
    for row in rows {
        for replay in replays {
            replay.set_day(row.day);
        }
        let session = sessions.entry(row.session).or_default();
        if session.scope != row.scope {
            session.space = space::Session::default();
            // Another field: nothing left of the caret is known any more.
            session.trail.clear();
            session.scope.clone_from(&row.scope);
        }
        let owner = row.session;
        match &row.event {
            Event::Engine(version) => {
                for session in sessions.values_mut() {
                    session.space = space::Session::default();
                }
                if version.is_some() {
                    engine = *version;
                }
            }
            Event::AiText => {
                session.trail.clear();
                session.space = space::Session::default();
            }
            Event::Key(key) => {
                session.space.key(key, row.timestamp_ms);
                let settled = replay_key(key, session, owner, engine, replays);
                let applied = match settled {
                    Some(StagedOutcome::AllApplied) => {
                        std::mem::take(&mut staged_auto_corrections).len()
                    }
                    Some(StagedOutcome::Applied) => {
                        usize::from(staged_auto_corrections.remove(&owner))
                    }
                    Some(StagedOutcome::Discarded) => {
                        staged_auto_corrections.remove(&owner);
                        0
                    }
                    None => 0,
                };
                result.auto_corrections_applied += applied;
            }
            Event::Commit(commit) => {
                result.commits += 1;
                let candidates = converter
                    .convert(
                        dictionary,
                        &commit.reading,
                        ConversionOptions {
                            initial_right_id: commit.left_context,
                            skip_input_repair: true,
                            ..ConversionOptions::default()
                        },
                    )
                    .map_err(|error| format!("conversion failed: {error:?}"))?;
                let pending = session
                    .pending
                    .take()
                    .filter(|pending| pending.reading == commit.reading);
                let space_conversion = row.scope == "normal" && session.space.converting();
                if row.scope == "normal" {
                    session.space.commit(
                        &mut result.space,
                        space::Observation {
                            time: row.timestamp_ms,
                            commit,
                            pending: pending.as_ref(),
                            candidates,
                            retyping: session.trail.r1_active(&commit.reading, candidates),
                            learning: &after,
                            unlearned: &unlearned,
                        },
                    );
                }
                // #487: the commit accepted the surface R1 showed first, and no
                // key changed the conversion before it.
                let auto = pending.as_ref().is_some_and(|pending| {
                    pending.r1_eligible
                        && !pending.moved
                        && pending.engine.is_some_and(|engine| engine >= R1_SINCE)
                        && pending.first_candidate == commit.surface
                        && session.trail.r1_active(&commit.reading, candidates)
                });
                if let (Some(pending), false) = (pending, candidates.is_empty()) {
                    let choose = |replay: &ReplayLearning<'_>| {
                        let choice = replay.first_candidate(
                            &commit.reading,
                            commit.left_context,
                            candidates,
                        );
                        (
                            Choice {
                                surface: candidates[choice.index].text().to_owned(),
                                learned: choice.learned,
                            },
                            choice.exact,
                        )
                    };
                    let (before_choice, before_exact) = choose(&before);
                    let (after_choice, _) = choose(&after);
                    let (previous_choice, _) = choose(&previous);
                    let (alternative_b_choice, _) = choose(&alternative_b);
                    let r1_choice = if pending.r1_eligible {
                        let select = if space_conversion {
                            ReplayLearning::first_candidate_with_trail
                        } else {
                            ReplayLearning::retype_candidate
                        };
                        let choice = select(
                            &after,
                            &commit.reading,
                            commit.left_context,
                            candidates,
                            &session.trail,
                        );
                        Choice {
                            surface: candidates[choice.index].text().to_owned(),
                            learned: choice.learned,
                        }
                    } else {
                        after_choice.clone()
                    };
                    if space_conversion {
                        result.space.cold_selection(
                            dictionary,
                            &unlearned,
                            &session.trail,
                            commit,
                            &pending.first_candidate,
                            candidates,
                        );
                        result.space.selection(
                            &r1_choice.surface,
                            &pending.first_candidate,
                            &commit.surface,
                        );
                    }
                    if before_exact
                        && pending
                            .engine
                            .is_some_and(|engine| engine >= FIDELITY_SINCE)
                    {
                        result.fidelity_conversions += 1;
                        if before_choice.surface == pending.first_candidate {
                            result.fidelity_matches += 1;
                        }
                    }
                    session.conversions.push(result.conversions.len());
                    result.conversions.push(Conversion {
                        reading: commit.reading.clone(),
                        committed: commit.surface.clone(),
                        final_choice: commit.surface.clone(),
                        before: before_choice,
                        after: after_choice,
                        r1: r1_choice,
                        previous: previous_choice,
                        alternative_b: alternative_b_choice,
                        shown: pending.first_candidate,
                        lattice_rank: candidates
                            .iter()
                            .take(RANKED_CANDIDATES)
                            .position(|candidate| candidate.text() == commit.surface),
                    });
                }
                let replayed = ReplayCommit {
                    reading: &commit.reading,
                    surface: &commit.surface,
                    left_context: commit.left_context,
                    right_context: commit.right_context,
                };
                let retype = session.trail.commit(replayed);
                if let Some(correction) = &retype.correction {
                    result.corrections += 1;
                    for rejected in correction.rejected() {
                        // The erased conversion's final choice is the retyped surface.
                        if let Some(&index) = session.conversions.iter().rev().find(|&&index| {
                            let conversion = &result.conversions[index];
                            conversion.reading == commit.reading && conversion.committed == rejected
                        }) {
                            result.conversions[index]
                                .final_choice
                                .clone_from(&commit.surface);
                        }
                    }
                } else if retype.retyped {
                    result.same_surface_retypes += 1;
                }
                let learnable = !session.transformed;
                let correction = retype.correction.as_ref();
                // Every commit settles the owner's previous staged record.
                result.auto_corrections_applied +=
                    usize::from(staged_auto_corrections.remove(&owner));
                if auto {
                    result.auto_commits += 1;
                    if correction.is_some() {
                        result.auto_corrections += 1;
                        staged_auto_corrections.insert(owner);
                    }
                }
                before.stage_commit(owner, replayed, learnable, correction);
                previous.stage_commit(owner, replayed, learnable, correction);
                if auto {
                    after.stage_commit(owner, replayed, learnable, None);
                    alternative_b.stage_commit(owner, replayed, false, None);
                } else {
                    after.stage_commit(owner, replayed, learnable, correction);
                    alternative_b.stage_commit(owner, replayed, learnable, correction);
                }
                session.last_commit = Some(commit.surface.clone());
            }
        }
    }
    Ok(result)
}

/// What one key did to the staged learning records.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StagedOutcome {
    /// A conversion learned every owner's record.
    AllApplied,
    /// The owner's record was learned.
    Applied,
    /// The owner's record was dropped.
    Discarded,
}

/// Drives one key row the way the dispatcher settles staged learning and
/// the correction trail.
fn replay_key(
    key: &KeyRow,
    session: &mut SessionReplay,
    owner: u64,
    engine: Option<(u32, u32, u32)>,
    replays: [&ReplayLearning<'_>; 4],
) -> Option<StagedOutcome> {
    let mut settled = None;
    if key.action.starts_with("transform_") {
        session.transformed = true;
    }
    if matches!(key.state_before, STATE_COMPOSING | STATE_PREDICTING)
        && key.state_after == STATE_CONVERTING
    {
        // A conversion learns every surviving commit before ranking.
        for replay in replays {
            replay.confirm_all_staged();
        }
        settled = Some(StagedOutcome::AllApplied);
        session.pending = Some(PendingConversion {
            reading: key.preedit_before.clone(),
            first_candidate: key.preedit_after.clone(),
            engine,
            r1_eligible: key.action == "convert",
            moved: false,
        });
    } else if key.state_before == STATE_CONVERTING
        && key.state_after == STATE_CONVERTING
        && key.preedit_before != key.preedit_after
    {
        // Another candidate, segment or transform: the user changed it.
        if let Some(pending) = &mut session.pending {
            pending.moved = true;
        }
    } else if key.action == "undo_commit" && key.delete_before > 0 {
        // The history does not record the host's outcome; assume applied.
        match &session.last_commit {
            Some(surface) => session.trail.undo_applied(surface),
            None => session.trail.clear(),
        }
        for replay in replays {
            replay.discard_staged(owner);
        }
        settled = Some(StagedOutcome::Discarded);
    } else if key.state_before == STATE_IDLE
        && key.state_after == STATE_IDLE
        && key.preedit_before.is_empty()
    {
        let erased = key.key_code == KEY_BACKSPACE && !key.consumed;
        if erased && key.modifiers & (MODIFIER_CTRL | MODIFIER_ALT) == 0 {
            session.trail.erase();
        } else {
            session.trail.clear();
        }
        for replay in replays {
            if erased {
                replay.discard_staged(owner);
            } else {
                replay.confirm_staged(owner);
            }
        }
        settled = Some(if erased {
            StagedOutcome::Discarded
        } else {
            StagedOutcome::Applied
        });
    }
    if key.state_after == STATE_IDLE {
        session.pending = None;
        session.transformed = false;
    }
    settled
}

/// How the two replays compare on the conversions where they differ.
#[derive(Debug, Default, PartialEq, Eq)]
struct Verdict {
    differing: usize,
    gain: usize,
    harm: usize,
    neither: usize,
    /// Harm where correction learning fell back to the dictionary order.
    dictionary_order_harm: usize,
}

impl Replay {
    /// Correction learning against the engine before #305.
    fn verdict(&self) -> Verdict {
        self.compare(|c| &c.before, |c| &c.after)
    }

    /// `new` against `old` on the conversions where they differ.
    fn compare(
        &self,
        old: impl Fn(&Conversion) -> &Choice,
        new: impl Fn(&Conversion) -> &Choice,
    ) -> Verdict {
        let mut verdict = Verdict::default();
        for conversion in &self.conversions {
            let (old, new) = (old(conversion), new(conversion));
            if old.surface == new.surface {
                continue;
            }
            verdict.differing += 1;
            if new.surface == conversion.final_choice {
                verdict.gain += 1;
            } else if old.surface == conversion.final_choice {
                verdict.harm += 1;
                if !new.learned && old.learned {
                    verdict.dictionary_order_harm += 1;
                }
            } else {
                verdict.neither += 1;
            }
        }
        verdict
    }

    /// The pre-registered #487 decision (`docs/decisions/issue-487-auto-selection-learning.md`):
    /// option A unless B gains more over 2.0.35, released only if the chosen
    /// option loses at most one first candidate per applied auto correction.
    fn auto_decision(&self) -> (char, Verdict, bool) {
        let a = self.compare(|c| &c.previous, |c| &c.after);
        let b = self.compare(|c| &c.previous, |c| &c.alternative_b);
        let net = |verdict: &Verdict| verdict.gain as i64 - verdict.harm as i64;
        let (option, chosen) = if net(&b) > net(&a) {
            ('B', b)
        } else {
            ('A', a)
        };
        let holds = -net(&chosen) <= self.auto_corrections_applied as i64;
        (option, chosen, holds)
    }

    /// The first row the product showed against the committed surface:
    /// matches, then the misses by lattice rank and by kind of difference.
    fn shown_lines(&self) -> [(&'static str, String); 4] {
        let mut correct = 0usize;
        let mut ranks = [0usize; 4];
        let mut differences = [0usize; 4];
        for conversion in &self.conversions {
            if conversion.shown == conversion.committed {
                correct += 1;
                continue;
            }
            ranks[match conversion.lattice_rank {
                Some(0) => 0,
                Some(1..=4) => 1,
                Some(_) => 2,
                None => 3,
            }] += 1;
            differences[difference(&conversion.shown, &conversion.committed)] += 1;
        }
        [
            ("shown-correct", correct.to_string()),
            (
                "shown-incorrect",
                (self.conversions.len() - correct).to_string(),
            ),
            (
                "shown-miss-rank",
                format!(
                    "1 {} 2-5 {} 6-30 {} absent {}",
                    ranks[0], ranks[1], ranks[2], ranks[3]
                ),
            ),
            (
                "shown-miss-difference",
                format!(
                    "kana-script {} kana-kanji {} kanji-swap {} other {}",
                    differences[0], differences[1], differences[2], differences[3]
                ),
            ),
        ]
    }

    fn fidelity_percent(&self) -> Option<u64> {
        (self.fidelity_conversions > 0).then(|| {
            u64::try_from(self.fidelity_matches * 100 / self.fidelity_conversions)
                .unwrap_or(u64::MAX)
        })
    }

    fn report(&self) -> String {
        let verdict = self.verdict();
        let fidelity = self.fidelity_percent();
        let gain_holds = verdict.gain >= 2 * (verdict.harm + verdict.dictionary_order_harm);
        let fidelity_holds = fidelity.is_some_and(|percent| percent >= RELEASE_FIDELITY_PERCENT);
        let mut output = String::new();
        let mut line = |name: &str, value: String| {
            output.push_str(name);
            output.push('\t');
            output.push_str(&value);
            output.push('\n');
        };
        line("history-rows", self.history_rows.to_string());
        line("history-days", self.history_days.to_string());
        line("seeded-records", self.seeded.to_string());
        line("seeded-rejections", self.seeded_rejections.to_string());
        line("commits", self.commits.to_string());
        line("conversions", self.conversions.len().to_string());
        for (name, value) in self.shown_lines() {
            line(name, value);
        }
        self.space.report(&mut line);
        self.feedback.report(&mut line);
        let r1_off_correct = self
            .conversions
            .iter()
            .filter(|conversion| conversion.after.surface == conversion.final_choice)
            .count();
        line("r1-off-correct", r1_off_correct.to_string());
        line(
            "r1-off-incorrect",
            (self.conversions.len() - r1_off_correct).to_string(),
        );
        let r1_changed = self
            .conversions
            .iter()
            .filter(|c| c.after.surface != c.r1.surface)
            .count();
        let r1_fixed = self
            .conversions
            .iter()
            .filter(|c| c.after.surface != c.final_choice && c.r1.surface == c.final_choice)
            .count();
        let r1_broken = self
            .conversions
            .iter()
            .filter(|c| c.after.surface == c.final_choice && c.r1.surface != c.final_choice)
            .count();
        line("r1-changed", r1_changed.to_string());
        line("r1-fixed", r1_fixed.to_string());
        line("r1-broken", r1_broken.to_string());
        line(
            "r1-gate",
            if r1_fixed >= 10 && r1_fixed >= 5 * r1_broken {
                "pass"
            } else {
                "fail"
            }
            .to_owned(),
        );
        line("corrections", self.corrections.to_string());
        line(
            "same-surface-retypes",
            self.same_surface_retypes.to_string(),
        );
        line("differing-conversions", verdict.differing.to_string());
        line("gain", verdict.gain.to_string());
        line("harm", verdict.harm.to_string());
        line("neither", verdict.neither.to_string());
        line(
            "dictionary-order-harm",
            verdict.dictionary_order_harm.to_string(),
        );
        line("auto-commits", self.auto_commits.to_string());
        line("auto-corrections", self.auto_corrections.to_string());
        line(
            "auto-corrections-applied",
            self.auto_corrections_applied.to_string(),
        );
        for (name, verdict) in [
            ("a", self.compare(|c| &c.previous, |c| &c.after)),
            ("b", self.compare(|c| &c.previous, |c| &c.alternative_b)),
        ] {
            line(
                &format!("{name}-vs-previous"),
                format!(
                    "differing {} gain {} harm {} neither {}",
                    verdict.differing, verdict.gain, verdict.harm, verdict.neither
                ),
            );
        }
        let (option, _, holds) = self.auto_decision();
        line(
            "auto-gate",
            format!("option {option} {}", if holds { "pass" } else { "fail" }),
        );
        line(
            "fidelity",
            format!(
                "{}/{} ({})",
                self.fidelity_matches,
                self.fidelity_conversions,
                fidelity.map_or_else(|| "n/a".to_owned(), |percent| format!("{percent}%"))
            ),
        );
        line(
            "gate",
            if gain_holds && fidelity_holds {
                "pass".to_owned()
            } else {
                format!(
                    "fail (gain rule {}, fidelity rule {})",
                    if gain_holds { "holds" } else { "fails" },
                    if fidelity_holds { "holds" } else { "fails" }
                )
            },
        );
        output
    }

    fn examples(&self) -> String {
        let mut output = String::from("reading\tfinal\tbefore\tafter\n");
        for conversion in &self.conversions {
            if conversion.before.surface != conversion.after.surface {
                output.push_str(&format!(
                    "{}\t{}\t{}\t{}\n",
                    conversion.reading,
                    conversion.final_choice,
                    conversion.before.surface,
                    conversion.after.surface
                ));
            }
        }
        output.push_str("# #487\nreading\tfinal\tprevious\tafter\talternative-b\n");
        for conversion in &self.conversions {
            if conversion.previous.surface != conversion.after.surface
                || conversion.previous.surface != conversion.alternative_b.surface
            {
                output.push_str(&format!(
                    "{}\t{}\t{}\t{}\t{}\n",
                    conversion.reading,
                    conversion.final_choice,
                    conversion.previous.surface,
                    conversion.after.surface,
                    conversion.alternative_b.surface
                ));
            }
        }
        output
    }
}

/// How `committed` differs from `shown`: 0 hiragana versus katakana only,
/// 1 kanji on one side only, 2 the same kana around other kanji, 3 other.
fn difference(shown: &str, committed: &str) -> usize {
    let fold = |text: &str| {
        text.chars()
            .map(|c| match c {
                '\u{30a1}'..='\u{30f6}' => char::from_u32(u32::from(c) - 0x60).unwrap_or(c),
                other => other,
            })
            .collect::<String>()
    };
    let kanji = |c: char| matches!(c, '\u{3400}'..='\u{9fff}' | '々');
    let has_kanji = |text: &str| text.chars().any(kanji);
    let others = |text: &str| text.chars().filter(|&c| !kanji(c)).collect::<String>();
    if fold(shown) == fold(committed) {
        0
    } else if has_kanji(shown) != has_kanji(committed) {
        1
    } else if has_kanji(shown) && others(shown) == others(committed) {
        2
    } else {
        3
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Right IDs: 1 仮名, 2 加奈 and 候補NN, 3 電気.
    fn dictionary_image() -> Vec<u8> {
        let mut source = String::from(
            "# license: MIT\nreading\tsurface\tleft_id\tright_id\tword_cost\tprediction_cost\tflags\tannotation\n\
             かな\t仮名\t0\t1\t100\t100\t\tfixture\n\
             かな\t加奈\t0\t2\t200\t200\t\tfixture\n\
             でんき\t電気\t0\t3\t100\t100\t\tfixture\n",
        );
        for index in 3..=6 {
            let cost = 200 + index * 10;
            source.push_str(&format!(
                "かな\t候補{index:02}\t0\t2\t{cost}\t{cost}\t\tfixture\n"
            ));
        }
        let entries = dictc_core::parse_entries("conversion.tsv", &source).expect("entries");
        let matrix = dictc_core::parse_connection(
            "matrix.tsv",
            "# license: MIT\nclasses\t4\ndefault\t0\n",
            false,
        )
        .expect("matrix");
        dictc_core::compile(&entries, &matrix).expect("dictionary image")
    }

    const DAY: u64 = 20_000;

    struct History {
        sequence: u64,
        text: String,
    }

    impl History {
        fn new() -> Self {
            Self {
                sequence: 0,
                text: String::from("# sakura-input-history-format: 1\nkind\tsequence\n"),
            }
        }

        fn row(&mut self, kind: &str, session: u64, fill: impl FnOnce(&mut Vec<String>)) {
            self.sequence += 1;
            let mut fields = vec![String::new(); HISTORY_COLUMNS];
            fields[0] = kind.to_owned();
            fields[1] = self.sequence.to_string();
            fields[2] = (DAY * DAY_MS + self.sequence).to_string();
            fields[3] = session.to_string();
            fields[4] = "normal".to_owned();
            fill(&mut fields);
            self.text.push_str(&fields.join("\t"));
            self.text.push('\n');
        }

        fn engine(&mut self, version: &str) {
            self.row("engine", 0, |fields| fields[38] = version.to_owned());
        }

        #[allow(clippy::too_many_arguments)]
        fn key(
            &mut self,
            session: u64,
            key_code: u16,
            modifiers: u8,
            states: (u8, u8),
            preedit: (&str, &str),
            delete_before: u16,
            action: &str,
        ) {
            self.row("key", session, |fields| {
                fields[5] = key_code.to_string();
                fields[7] = modifiers.to_string();
                fields[8] = "false".to_owned();
                fields[9] = "false".to_owned();
                fields[10] = states.0.to_string();
                fields[11] = states.1.to_string();
                fields[14] = preedit.0.to_owned();
                fields[15] = preedit.1.to_owned();
                fields[17] = delete_before.to_string();
                fields[18] = "false".to_owned();
                fields[19] = action.to_owned();
                fields[20] = "0".to_owned();
            });
        }

        /// Space on a composition, showing `first` as the first candidate.
        fn convert(&mut self, session: u64, reading: &str, first: &str) {
            self.key(
                session,
                2,
                0,
                (STATE_COMPOSING, STATE_CONVERTING),
                (reading, first),
                0,
                "convert",
            );
        }

        /// The commit record, then the Enter that produced it.
        fn commit(&mut self, session: u64, reading: &str, surface: &str, left: u16, right: u16) {
            self.row("commit", session, |fields| {
                fields[21] = reading.to_owned();
                fields[22] = surface.to_owned();
                fields[23] = left.to_string();
                fields[24] = right.to_string();
            });
            self.key(
                session,
                3,
                0,
                (STATE_CONVERTING, STATE_IDLE),
                (surface, ""),
                0,
                "commit",
            );
        }

        fn backspace(&mut self, session: u64) {
            self.key(
                session,
                KEY_BACKSPACE,
                0,
                (STATE_IDLE, STATE_IDLE),
                ("", ""),
                0,
                "unbound",
            );
        }

        fn arrow(&mut self, session: u64) {
            self.key(
                session,
                8,
                0,
                (STATE_IDLE, STATE_IDLE),
                ("", ""),
                0,
                "unbound",
            );
        }
    }

    /// 仮名 learned eight times after 電気, before the history starts.
    fn seeded_learning() -> String {
        let mut text = String::from(
            "# sakura-learning-format: 3\nsequence\tday\tleft-context\tright-context\treading\tsurface\n",
        );
        for sequence in 1..=8 {
            text.push_str(&format!("{sequence}\t{}\t3\t1\tかな\t仮名\n", DAY - 1));
        }
        // Learned during the history window: never seeded.
        text.push_str(&format!("9\t{DAY}\t3\t2\tかな\t加奈\n"));
        text
    }

    #[test]
    fn issue_498_counts_edits_without_inventing_corrections() {
        let mut h = History::new();
        for session in 1..=6 {
            h.convert(session, "かな", "仮名");
            h.commit(session, "かな", "仮名", session as u16, 1);
            match session {
                1 => h.backspace(session),
                2 | 3 => {
                    h.commit(session, "の", "の", 0, 0);
                    h.backspace(session);
                    if session == 2 {
                        h.backspace(session);
                    }
                }
                4 => {
                    h.arrow(session);
                    h.backspace(session);
                }
                5 => {
                    h.backspace(session);
                    h.backspace(session);
                }
                _ => {
                    h.key(session, 5, 2, (0, 1), ("", "かな"), 2, "undo_commit");
                    h.backspace(session);
                }
            }
        }
        let result = run(
            &h,
            &format!("1\t{DAY}\t2\t1\tかな\t仮名\n#reject\t2\t{DAY}\t1\t1\tかな\t仮名\n"),
        );
        let report = result.report();
        assert!(report.contains("edit-partial\t2\n"));
        assert!(report.contains("edit-immediate\tunique 1 retained 0\n"));
        assert!(report.contains("edit-after-commit\tunique 1 retained 1\n"));
        assert!(report.contains("space-partial-retypes\t0\n"));
        assert!(!report.contains("仮名"));
    }

    #[test]
    fn issue_498_mixed_ascii_separates_direct_cancel_and_expiry() {
        let mut h = History::new();
        for session in 1..=4 {
            h.convert(session, "あx", "ax");
            if session == 2 {
                h.key(session, 5, 0, (2, 1), ("ax", "あx"), 0, "cancel");
            }
            h.commit(session, "あx", "ax", 0, 0);
            h.backspace(session);
            if session == 3 {
                h.sequence += 5001;
            }
            h.backspace(if session == 4 { 7 } else { session });
        }
        h.convert(5, "usb", "USB");
        h.commit(5, "usb", "USB", 0, 0);
        let report = run(&h, "").report();
        assert!(report.contains("mixed-ascii-direct\tcommits 1 erased 1\n"));
        assert!(report.contains("mixed-ascii-space\tcommits 3 erased 1\n"));
        assert!(report.contains("edit-partial\t1\n"));
    }

    fn run(history: &History, learning: &str) -> Replay {
        run_from(history, learning, None)
    }

    fn run_from(
        history: &History,
        learning: &str,
        initial_engine: Option<(u32, u32, u32)>,
    ) -> Replay {
        let image = dictionary_image();
        let dictionary = Dictionary::parse(&image).expect("dictionary");
        let rows = parse_history(&history.text).expect("history");
        let records = parse_learning(learning).expect("learning");
        replay(&dictionary, &rows, &records, initial_engine).expect("replay")
    }

    /// 電気 then かな→仮名 in `session`, as the user typed it.
    fn denki_then_kana(history: &mut History, session: u64, first: &str, surface: &str) {
        history.convert(session, "でんき", "電気");
        history.commit(session, "でんき", "電気", 0, 3);
        history.convert(session, "かな", first);
        let right = if surface == "仮名" { 1 } else { 2 };
        history.commit(session, "かな", surface, 3, right);
    }

    #[test]
    fn a_correction_is_counted_and_turns_the_next_conversion_into_a_gain() {
        let mut history = History::new();
        history.engine("2.0.15");
        denki_then_kana(&mut history, 1, "仮名", "仮名");
        history.backspace(1);
        history.backspace(1);
        history.convert(1, "かな", "仮名");
        // Retyped after the erase: the carried left context is gone (#273).
        history.commit(1, "かな", "加奈", 0, 2);
        history.arrow(1);
        // Later, in another field: the user again ends with 加奈.
        denki_then_kana(&mut history, 2, "仮名", "加奈");

        let replay = run(&history, &seeded_learning());
        assert_eq!(replay.seeded, 8);
        assert_eq!(replay.commits, 5);
        assert_eq!(replay.conversions.len(), 5);
        assert_eq!(replay.corrections, 1);
        assert_eq!(replay.same_surface_retypes, 0);
        assert_eq!(replay.auto_commits, 0, "2.0.15 had no R1 selection");
        assert_eq!(
            replay.verdict(),
            Verdict {
                differing: 1,
                gain: 1,
                harm: 0,
                neither: 0,
                dictionary_order_harm: 0,
            }
        );
        // The erased conversion's final choice became the retyped surface.
        let erased = replay
            .conversions
            .iter()
            .find(|conversion| conversion.committed == "仮名")
            .expect("erased conversion");
        assert_eq!(erased.final_choice, "加奈");
        // Exact learning picked 仮名 after 電気 twice and, in the second
        // session, 電気 itself; the history showed the same first candidates.
        assert_eq!(replay.fidelity_conversions, 3);
        assert_eq!(replay.fidelity_matches, 3);
        assert!(
            replay.report().contains("gate\tpass\n"),
            "{}",
            replay.report()
        );
    }

    #[test]
    fn space_audit_excludes_cancel_and_transforms_without_redefining_shown() {
        let mut h = History::new();
        h.convert(1, "かな", "仮名");
        h.key(1, 1, 0, (2, 1), ("仮名", "かな"), 0, "cancel");
        h.commit(1, "かな", "かな", 0, 0);
        h.key(1, 17, 0, (1, 2), ("かな", "カナ"), 0, "mode_kana_cycle");
        h.commit(1, "かな", "カナ", 0, 0);
        h.convert(1, "かな", "仮名");
        h.key(1, 1, 0, (2, 1), ("仮名", "かな"), 0, "cancel");
        h.convert(1, "かな", "仮名");
        h.key(1, 2, 0, (2, 2), ("仮名", "加奈"), 0, "candidate_next");
        h.commit(1, "かな", "加奈", 0, 2);
        let replay = run(&h, "");
        assert_eq!(replay.conversions.len(), 3);
        let report = replay.report();
        for line in [
            "space-conversions\t1",
            "space-changed\t1",
            "space-changed-rank-2-5\t1",
            "space-replayed\t1",
            "space-reproduced\t1",
            "space-match-commit\t0",
            "space-cold-all-match\t0",
            "space-cold-readings\t1",
            "space-cold-readings-match\t0",
            "space-cold-words\t1",
            "space-cold-match\t0",
            "space-cold-changed\t1",
            "space-cold-match-changed\t0",
            "space-cold-changed-top15\t1",
            "space-cold-match-changed-top15\t0",
            "space-cold-miss-rank-2\t1",
            "space-cold-miss-used-elsewhere\t0",
        ] {
            assert!(report.lines().any(|l| l == line), "{line}");
        }
    }

    #[test]
    fn conflicting_spelling_is_counted_even_if_committed_later() {
        let mut h = History::new();
        h.convert(1, "かな", "仮名");
        h.commit(1, "かな", "加奈", 0, 2);
        h.convert(2, "かな", "仮名");
        h.commit(2, "かな", "仮名", 0, 1);
        let report = run(&h, "").report();
        for expected in [
            "space-cold-words\t2",
            "space-cold-match\t1",
            "space-cold-miss-rank-2\t1",
            "space-cold-miss-used-elsewhere\t1",
        ] {
            assert!(report.lines().any(|line| line == expected), "{expected}");
        }
    }

    #[test]
    fn untrained_space_uses_the_erased_word_without_learning_from_it() {
        for interrupted in [false, true] {
            let mut h = History::new();
            h.commit(1, "かな", "仮名", 0, 1);
            h.commit(1, "を", "を", 1, 0);
            for _ in 0..3 {
                h.backspace(1);
            }
            if interrupted {
                h.arrow(1);
            }
            h.convert(1, "かな", "仮名");
            h.commit(1, "かな", "加奈", 0, 2);
            let report = run(&h, "").report();
            let hits = usize::from(!interrupted);
            for metric in ["all-match", "match", "match-changed"] {
                assert!(report.contains(&format!("space-cold-{metric}\t0\n")));
                assert!(
                    report.contains(&format!("space-untrained-{metric}\t{hits}\n")),
                    "{metric}"
                );
            }
            assert!(report.contains("space-cold-changed\t1\n"));
        }
    }

    #[test]
    fn cold_word_audit_ignores_learning_and_nonzero_left_context() {
        let mut h = History::new();
        h.convert(1, "かな", "加奈");
        h.commit(1, "かな", "加奈", 0, 2);
        h.convert(1, "かな", "加奈");
        h.commit(1, "かな", "仮名", 2, 1);
        h.convert(2, "かな", "加奈");
        h.commit(2, "かな", "仮名", 0, 1);
        let report = run(&h, "").report();
        for expected in [
            "space-cold-readings\t1",
            "space-cold-readings-match\t0",
            "space-cold-word-readings\t1",
            "space-cold-word-readings-match\t0",
            "space-cold-words\t2",
            "space-cold-match\t1",
            "space-cold-changed\t1",
            "space-cold-match-changed\t1",
        ] {
            assert!(report.lines().any(|line| line == expected), "{expected}");
        }
    }

    #[test]
    fn space_retypes_require_an_uninterrupted_erase_and_kept_replacement() {
        for interrupt in [
            "none",
            "undo_commit",
            "arrow",
            "other-session",
            "cancel",
            "restart",
            "over-erase",
            "re-erase",
            "different-reading",
            "repeat",
            "late",
        ] {
            let mut h = History::new();
            h.convert(1, "でんきかな", "電気仮名");
            h.commit(1, "でんきかな", "電気仮名", 0, 1);
            if interrupt == "late" {
                h.sequence += 16_000;
            }
            h.backspace(1);
            h.backspace(1);
            if interrupt == "repeat" {
                h.text = h.text.replace("\t5\t\t0\tfalse\t", "\t5\t\t0\ttrue\t");
            }
            if interrupt == "arrow" {
                h.arrow(1);
            }
            match interrupt {
                "cancel" => h.key(1, 1, 0, (1, 0), ("かな", ""), 0, "cancel"),
                "restart" => h.engine("2.0.37"),
                "over-erase" => {
                    for _ in 0..3 {
                        h.backspace(1);
                    }
                }
                _ => {}
            }
            h.commit(
                if interrupt == "other-session" { 2 } else { 1 },
                if interrupt == "different-reading" {
                    "かね"
                } else {
                    "かな"
                },
                "加奈",
                0,
                2,
            );
            if interrupt == "undo_commit" {
                h.key(1, 1, 0, (0, 0), ("", ""), 2, "undo_commit");
            } else if interrupt == "re-erase" {
                h.backspace(1);
            }
            h.commit(1, "かな", "仮名", 0, 1);
            let report = run(&h, "").report();
            let count = usize::from(interrupt == "none");
            assert!(
                report
                    .lines()
                    .any(|l| l == format!("space-partial-retypes\t{count}")),
                "{interrupt}: {report}"
            );
        }
    }

    #[test]
    fn partial_experiment_compares_only_the_next_independent_choice() {
        let mut h = History::new();
        h.convert(1, "でんきかな", "電気加奈");
        h.commit(1, "でんきかな", "電気加奈", 0, 2);
        h.backspace(1);
        h.backspace(1);
        h.convert(1, "かな", "加奈");
        h.key(1, 2, 0, (2, 2), ("加奈", "仮名"), 0, "candidate_next");
        h.commit(1, "かな", "仮名", 0, 1);
        h.commit(1, "でんき", "電気", 0, 3);
        for _ in 0..2 {
            h.convert(1, "でんきかな", "電気加奈");
            h.key(
                1,
                2,
                0,
                (2, 2),
                ("電気加奈", "電気仮名"),
                0,
                "candidate_next",
            );
            h.commit(1, "でんきかな", "電気仮名", 0, 1);
        }
        let seed: String = (1..=8)
            .map(|i| format!("{i}\t{}\t0\t2\tでんきかな\t電気加奈\n", DAY - 1))
            .collect();
        let report = run(&h, &seed).report();
        for line in [
            "partial-followups\t1",
            "partial-bypass\tscored 1 gain 1 harm 0 both-miss 0",
            "partial-promote\tscored 1 gain 1 harm 0 both-miss 0",
        ] {
            assert!(report.lines().any(|l| l == line), "{report}");
        }
        assert!(!report.contains("電気"));
    }

    #[test]
    fn shown_counts_only_commits_that_followed_a_conversion() {
        let mut history = History::new();
        history.engine("2.0.36");
        // Shown 仮名, another candidate chosen: a miss at lattice rank 2.
        history.convert(1, "かな", "仮名");
        history.commit(1, "かな", "加奈", 0, 2);
        // Shown and committed.
        history.convert(1, "でんき", "電気");
        history.commit(1, "でんき", "電気", 2, 3);
        // Committed without a conversion key: not counted.
        history.commit(1, "かな", "かな", 3, 1);
        // A conversion left without a commit: not counted.
        history.convert(1, "かな", "仮名");
        history.key(
            1,
            4,
            0,
            (STATE_CONVERTING, STATE_IDLE),
            ("仮名", ""),
            0,
            "cancel",
        );

        let report = run(&history, &seeded_learning()).report();
        for line in [
            "shown-correct\t1\n",
            "shown-incorrect\t1\n",
            "shown-miss-rank\t1 0 2-5 1 6-30 0 absent 0\n",
            "shown-miss-difference\tkana-script 0 kana-kanji 0 kanji-swap 1 other 0\n",
        ] {
            assert!(report.contains(line), "missing {line:?} in {report}");
        }
        assert!(!report.contains("仮名"), "the report holds counts only");
    }

    #[test]
    fn a_difference_is_named_by_what_changed() {
        assert_eq!(difference("かな", "カナ"), 0);
        assert_eq!(difference("仮名", "かな"), 1);
        assert_eq!(difference("寒い", "侘い"), 2);
        assert_eq!(difference("仮名だ", "加奈で"), 3);
    }

    #[test]
    fn a_same_surface_retype_is_counted_without_a_correction() {
        let mut history = History::new();
        history.engine("2.0.15");
        denki_then_kana(&mut history, 1, "仮名", "仮名");
        history.backspace(1);
        history.backspace(1);
        history.convert(1, "かな", "仮名");
        history.commit(1, "かな", "仮名", 0, 1);

        let replay = run(&history, &seeded_learning());
        assert_eq!(replay.corrections, 0);
        assert_eq!(replay.same_surface_retypes, 1);
        assert_eq!(replay.verdict().differing, 0);
    }

    #[test]
    fn an_interrupted_erase_is_not_a_correction() {
        let mut history = History::new();
        history.engine("2.0.15");
        denki_then_kana(&mut history, 1, "仮名", "仮名");
        history.backspace(1);
        history.arrow(1);
        history.backspace(1);
        history.convert(1, "かな", "仮名");
        history.commit(1, "かな", "加奈", 0, 2);

        let replay = run(&history, &seeded_learning());
        assert_eq!(replay.corrections, 0);
        assert_eq!(replay.same_surface_retypes, 0);
    }

    #[test]
    fn a_later_kept_choice_of_the_erased_surface_counts_as_harm() {
        let mut history = History::new();
        history.engine("2.0.15");
        denki_then_kana(&mut history, 1, "仮名", "仮名");
        history.backspace(1);
        history.backspace(1);
        history.convert(1, "かな", "仮名");
        history.commit(1, "かな", "加奈", 0, 2);
        history.arrow(1);
        // Later the user keeps 仮名 after 電気 after all.
        denki_then_kana(&mut history, 2, "仮名", "仮名");

        let replay = run(&history, &seeded_learning());
        let verdict = replay.verdict();
        assert_eq!((verdict.gain, verdict.harm), (0, 1));
        assert!(replay.report().contains("gate\tfail (gain rule fails"));
    }

    #[test]
    fn fidelity_reads_only_exact_learning_on_recent_engines() {
        let mut history = History::new();
        history.engine("2.0.12");
        denki_then_kana(&mut history, 1, "候補03", "仮名");
        history.engine("2.0.13");
        denki_then_kana(&mut history, 2, "候補03", "仮名");

        let replay = run(&history, &seeded_learning());
        // 2.0.12 is too old to count. On 2.0.13 the learned 電気 agrees with
        // the history and the learned 仮名 does not.
        assert_eq!(replay.fidelity_conversions, 2);
        assert_eq!(replay.fidelity_matches, 1);
        assert!(replay.report().contains("fidelity\t1/2 (50%)\n"));
    }

    #[test]
    fn a_kana_correction_that_falls_back_to_the_dictionary_order_is_counted() {
        let mut learning = String::from(
            "# sakura-learning-format: 3\nsequence\tday\tleft-context\tright-context\treading\tsurface\n",
        );
        for sequence in 1..=8 {
            learning.push_str(&format!("{sequence}\t{}\t3\t2\tかな\t加奈\n", DAY - 1));
        }
        let mut history = History::new();
        history.engine("2.0.15");
        denki_then_kana(&mut history, 1, "加奈", "加奈");
        history.backspace(1);
        history.backspace(1);
        history.convert(1, "かな", "加奈");
        history.key(
            1,
            38,
            0,
            (STATE_CONVERTING, STATE_CONVERTING),
            ("加奈", "カナ"),
            0,
            "transform_katakana",
        );
        history.commit(1, "かな", "カナ", 0, 0);
        history.arrow(1);
        // Later the user keeps 加奈 after 電気 after all.
        denki_then_kana(&mut history, 2, "加奈", "加奈");

        let replay = run(&history, &learning);
        assert_eq!(replay.corrections, 1);
        let verdict = replay.verdict();
        assert_eq!(verdict.differing, 1);
        assert_eq!(verdict.harm, 1);
        assert_eq!(verdict.dictionary_order_harm, 1);
        let later = replay.conversions.last().expect("later conversion");
        assert_eq!(later.before.surface, "加奈");
        assert_eq!(later.after.surface, "仮名");
        assert!(!later.after.learned);
    }

    #[test]
    fn history_fields_are_unescaped_and_rows_need_every_column() {
        assert_eq!(unescape(r"a\tb\\c\nd"), "a\tb\\c\nd");
        assert!(parse_history("key\t1\t2\n").is_err());
        let mut history = History::new();
        history.row("diag", 0, |_| {});
        history.engine("2.0.15");
        let with_extra = history.text.replace("2.0.15\t\n", "2.0.15\t\textra\n");
        let parsed = parse_history(&with_extra).expect("current history columns");
        assert_eq!(parsed.len(), 1);
        assert!(matches!(parsed[0].event, Event::Engine(Some((2, 0, 15)))));
        assert_eq!(parse_version("2.0.13"), Some((2, 0, 13)));
        assert_eq!(parse_version("2.0"), None);
        let learning = parse_learning(
            "# sakura-learning-format: 3\nsequence\tday\tleft-context\tright-context\treading\tsurface\n1\t2\t7\t9\tかな\t仮\\t名\n#reject\t2\t2\t7\t9\tかな\t加奈\n",
        )
        .expect("learning");
        assert_eq!(learning.len(), 2);
        assert_eq!(learning[0].surface, "仮\t名");
        assert!(learning[1].rejection);
    }

    #[test]
    fn r1_replay_compares_choices_against_the_final_corrected_surface() {
        let mut history = History::new();
        history.convert(1, "かな", "仮名");
        history.commit(1, "かな", "仮名", 0, 1);
        history.backspace(1);
        history.backspace(1);
        history.convert(1, "かな", "仮名");
        history.commit(1, "かな", "加奈", 0, 2);
        let result = run(&history, "");
        assert_eq!(result.conversions.len(), 2);
        assert_eq!(result.conversions[0].final_choice, "加奈");
        assert_eq!(result.conversions[1].after.surface, "仮名");
        assert_eq!(result.conversions[1].r1.surface, "加奈");
        assert!(result.report().contains("r1-fixed\t1\n"));
        assert!(result.report().contains("r1-broken\t0\n"));
    }

    #[test]
    fn r1_replay_does_not_apply_to_kana_cycle() {
        let mut history = History::new();
        history.convert(1, "かな", "仮名");
        history.commit(1, "かな", "仮名", 0, 1);
        history.backspace(1);
        history.backspace(1);
        history.key(
            1,
            2,
            0,
            (STATE_COMPOSING, STATE_CONVERTING),
            ("かな", "カナ"),
            0,
            "mode_kana_cycle",
        );
        history.commit(1, "かな", "加奈", 0, 2);
        let result = run(&history, "");
        let kana_cycle = result.conversions.last().expect("kana cycle");
        assert_eq!(kana_cycle.r1, kana_cycle.after);
        assert!(result.report().contains("r1-changed\t0\n"));
    }

    /// 仮名 kept after 電気, erased whole, and the R1 selection 加奈 accepted
    /// with Enter on 2.0.34; `between` runs before that commit.
    fn auto_retype(history: &mut History, between: impl FnOnce(&mut History)) {
        history.engine("2.0.34");
        denki_then_kana(history, 1, "仮名", "仮名");
        history.backspace(1);
        history.backspace(1);
        history.convert(1, "かな", "加奈");
        between(history);
        history.commit(1, "かな", "加奈", 0, 2);
    }

    #[test]
    fn an_accepted_auto_selection_rejects_nothing_in_the_shipping_replay() {
        let mut history = History::new();
        auto_retype(&mut history, |_| {});
        history.arrow(1);
        // Later the user keeps 仮名 after 電気.
        denki_then_kana(&mut history, 2, "仮名", "仮名");

        let replay = run(&history, &seeded_learning());
        assert_eq!(replay.corrections, 1);
        assert_eq!(replay.auto_commits, 1);
        assert_eq!(replay.auto_corrections, 1);
        assert_eq!(replay.auto_corrections_applied, 1);
        let later = replay.conversions.last().expect("later conversion");
        assert_eq!(later.previous.surface, "加奈", "2.0.35 rejected 仮名");
        assert_eq!(later.after.surface, "仮名");
        assert_eq!(later.alternative_b.surface, "仮名");
        let report = replay.report();
        assert!(
            report.contains("a-vs-previous\tdiffering 1 gain 1 harm 0 neither 0\n"),
            "{report}"
        );
        assert!(report.contains("auto-gate\toption A pass\n"), "{report}");
    }

    #[test]
    fn rows_before_the_first_engine_row_use_the_initial_engine() {
        let mut history = History::new();
        denki_then_kana(&mut history, 1, "仮名", "仮名");
        history.backspace(1);
        history.backspace(1);
        history.convert(1, "かな", "加奈");
        history.commit(1, "かな", "加奈", 0, 2);
        history.arrow(1);

        assert_eq!(run(&history, &seeded_learning()).auto_commits, 0);
        let replay = run_from(&history, &seeded_learning(), Some((2, 0, 34)));
        assert_eq!(replay.auto_commits, 1);
        assert_eq!(
            run_from(&history, &seeded_learning(), Some((2, 0, 33))).auto_commits,
            0
        );
        let options = parse_options(
            ["--history", "h", "--learning", "l", "--dictionary", "d"]
                .into_iter()
                .chain(["--initial-engine", "2.0.34"])
                .map(std::ffi::OsString::from),
        )
        .expect("options");
        assert_eq!(options.initial_engine, Some((2, 0, 34)));
        assert!(parse_options(
            ["--history", "h", "--learning", "l", "--dictionary", "d"]
                .into_iter()
                .chain(["--initial-engine", "2.0"])
                .map(std::ffi::OsString::from),
        )
        .is_err());
    }

    #[test]
    fn a_selection_moved_away_and_back_is_not_an_auto_commit() {
        let mut history = History::new();
        auto_retype(&mut history, |history| {
            for preedit in [("加奈", "候補03"), ("候補03", "加奈")] {
                history.key(
                    1,
                    40,
                    0,
                    (STATE_CONVERTING, STATE_CONVERTING),
                    preedit,
                    0,
                    "candidate_next",
                );
            }
        });
        history.arrow(1);

        let replay = run(&history, &seeded_learning());
        assert_eq!(replay.corrections, 1);
        assert_eq!(replay.auto_commits, 0);
    }

    #[test]
    fn an_auto_commit_erased_at_once_applies_no_correction() {
        let mut history = History::new();
        auto_retype(&mut history, |_| {});
        history.backspace(1);

        let replay = run(&history, &seeded_learning());
        assert_eq!(replay.auto_commits, 1);
        assert_eq!(replay.auto_corrections, 1);
        assert_eq!(replay.auto_corrections_applied, 0);
    }
}
