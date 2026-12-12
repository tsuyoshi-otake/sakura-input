//! #507: measure the public conversion rows at the two user-visible stages
//! absent from the core snapshot. No private history or installed dictionary.
//! Set SAKURA_SYSTEM_DIC to the job's built dictionary. Only a deliberate
//! local SAKURA_UPDATE_SPACE_SNAPSHOT=1 may produce a baseline for review.
use std::collections::HashSet;
use std::fmt::Write;
use std::path::Path;
use std::sync::Arc;
use std::{env, fs};

use sakura_core::{ConversionOptions, Converter, InputMethod, Preferences};
use sakura_engine::dictionary::{self, ConversionService};
use sakura_engine::dispatch::{Dispatcher, Reply};
use sakura_engine::learning::LearningService;
use sakura_proto::{
    InputScope, KeyCode, KeyInput, Modifiers, OutputBuf, Request, Response, UnderlineKind,
};

const HEADER: &str = "id\tspace_state\tspace\tenter_state\tenter";

fn rows<'a, const N: usize>(source: &'a str, header: &str) -> Vec<[&'a str; N]> {
    let mut lines = source.lines();
    assert_eq!(lines.next(), Some(header), "unexpected corpus header");
    let mut ids = HashSet::new();
    lines
        .map(|line| {
            let fields: [&str; N] = line
                .split('\t')
                .collect::<Vec<_>>()
                .try_into()
                .unwrap_or_else(|_| panic!("expected {N} columns in {line:?}"));
            let id = fields[0];
            assert!(
                !id.is_empty() && ids.insert(id),
                "empty or duplicate ID {id}"
            );
            fields
        })
        .collect()
}

// Same strict / accepted variant / miss states as conversion.snapshot.tsv.
fn score(text: &str, expected: &str, variants: &str) -> u8 {
    if text == expected {
        2
    } else if variants.split('|').any(|v| !v.is_empty() && v == text) {
        1
    } else {
        0
    }
}

fn dispatch_row(service: &Arc<ConversionService>, id: &str, reading: &str) -> (String, String) {
    let mut dispatcher = Dispatcher::new_with_configuration(
        service.clone(),
        Arc::new(LearningService::memory()),
        Preferences {
            input_method: InputMethod::Kana,
            ..Preferences::default()
        },
    )
    .expect("isolated dispatcher");
    let mut out = OutputBuf::new();
    let session = match dispatcher.dispatch(
        &Request::CreateSession {
            process_name: "fixture.exe".to_owned(),
        },
        &mut out,
    ) {
        Reply::Message(Response::SessionCreated { session, .. }) => session,
        other => panic!("{id}: session not created: {other:?}"),
    };
    assert!(matches!(
        dispatcher.dispatch(
            &Request::SetInputScope {
                session,
                scope: InputScope::Normal,
            },
            &mut out,
        ),
        Reply::Message(Response::Ok)
    ));
    let mut send = |out: &mut OutputBuf, code, ch| {
        let key = KeyInput {
            code,
            ch,
            modifiers: Modifiers::NONE,
            repeat: false,
            test_only: false,
        };
        let reply = dispatcher.dispatch(&Request::SendKey { session, key }, out);
        assert!(
            matches!(reply, Reply::Output) && out.consumed && !out.beep,
            "{id}: key {key:?} not evaluated: {reply:?}"
        );
    };
    for ch in reading.chars() {
        send(&mut out, KeyCode::Char, Some(ch));
        assert_eq!(out.commit_text(), None, "{id}: committed while typing");
    }
    assert_eq!(out.preedit_text(), reading, "{id}: reading before Space");
    send(&mut out, KeyCode::Space, None);
    assert_eq!(out.commit_text(), None, "{id}: committed on Space");
    assert!(
        out.segments()
            .iter()
            .any(|segment| segment.underline == UnderlineKind::Focused),
        "{id}: no focused conversion segment"
    );
    let shown = out.preedit_text().to_owned();
    send(&mut out, KeyCode::Enter, None);
    let committed = out
        .commit_text()
        .filter(|text| !text.is_empty())
        .unwrap_or_else(|| panic!("{id}: no Enter commit"));
    assert!(out.preedit_text().is_empty(), "{id}: partial commit");
    (shown, committed.to_owned())
}

// Compare even the surface of two equally scored rows. Summing states
// would let one improvement mask a regression in another sentence.
fn changes(baseline: &str, measured: &str) -> Vec<String> {
    let before = rows::<5>(baseline, HEADER);
    let after = rows::<5>(measured, HEADER);
    assert_eq!(before.len(), after.len(), "missing or extra Space rows");
    let mut changed = Vec::new();
    for (old, new) in before.iter().zip(after) {
        assert_eq!(old[0], new[0], "Space row ID mismatch");
        for (stage, i) in [("Space", 1), ("Enter", 3)] {
            if old[i..=i + 1] != new[i..=i + 1] {
                changed.push(format!(
                    "{} {stage}: {} {:?} -> {} {:?}",
                    old[0],
                    old[i],
                    old[i + 1],
                    new[i],
                    new[i + 1]
                ));
            }
        }
    }
    changed
}

#[test]
fn equal_totals_cannot_hide_a_lost_row_or_a_changed_surface() {
    let before = format!("{HEADER}\na\t0\t甲\t0\t甲\nb\t2\t乙\t2\t乙\nc\t1\t丙\t1\t丙\n");
    let after = format!("{HEADER}\na\t2\t乙\t2\t乙\nb\t0\t甲\t0\t甲\nc\t1\t丙\t1\t丁\n");
    let changed = changes(&before, &after);
    assert_eq!(changed.len(), 5);
    assert!(changed[2].starts_with("b Space: 2"));
    assert!(changed[3].starts_with("b Enter: 2"));
    assert!(changed[4].starts_with("c Enter: 1"));
}

#[test]
#[ignore = "needs the built system dictionary in SAKURA_SYSTEM_DIC"]
fn issue_507_space_and_commit_match_snapshot() {
    let update = env::var_os("SAKURA_UPDATE_SPACE_SNAPSHOT").is_some_and(|v| v == "1");
    assert!(
        !update || (env::var_os("CI").is_none() && env::var_os("GITHUB_ACTIONS").is_none()),
        "snapshot updates are local only"
    );
    let path = env::var_os("SAKURA_SYSTEM_DIC").expect("set SAKURA_SYSTEM_DIC");
    let service = dictionary::open(Path::new(&path)).expect("load the built dictionary");
    let dictionary = service.dictionary();
    let mut converter = Converter::new();
    let corpus = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../corpus/accuracy");
    let input = fs::read_to_string(corpus.join("conversion.tsv")).unwrap();
    let core = fs::read_to_string(corpus.join("conversion.snapshot.tsv")).unwrap();
    let cases = rows::<5>(&input, "id\tslice\treading\texpected\tvariants");
    let tops = rows::<3>(&core, "id\tstate\ttop");
    assert!(cases.len() >= 1_650, "public conversion corpus truncated");
    assert_eq!(cases.len(), tops.len(), "missing or extra core rows");
    let mut measured = format!("{HEADER}\n");
    for ([id, _, reading, expected, variants], [core_id, state, top]) in
        cases.iter().copied().zip(tops)
    {
        assert_eq!(id, core_id, "core row ID mismatch");
        assert!(
            !reading.is_empty() && !expected.is_empty(),
            "{id}: incomplete input"
        );
        let candidates = converter
            .convert(&dictionary, reading, ConversionOptions::default())
            .unwrap_or_else(|error| panic!("{id}: conversion failed: {error}"));
        let actual = candidates
            .first()
            .unwrap_or_else(|| panic!("{id}: no core candidates"))
            .text();
        assert_eq!(actual, top, "{id}: core surface");
        assert_eq!(
            score(actual, expected, variants).to_string(),
            state,
            "{id}: core score"
        );
        let (shown, committed) = dispatch_row(&service, id, reading);
        let space = score(&shown, expected, variants);
        let enter = score(&committed, expected, variants);
        writeln!(measured, "{id}\t{space}\t{shown}\t{enter}\t{committed}").unwrap();
    }
    let snapshot = corpus.join("space.snapshot.tsv");
    if update {
        assert_eq!(rows::<5>(&measured, HEADER).len(), cases.len());
        fs::write(snapshot, measured).unwrap();
    } else {
        let baseline = fs::read_to_string(snapshot).expect("read space.snapshot.tsv");
        let changed = changes(&baseline, &measured);
        assert!(
            changed.is_empty(),
            "Space / Enter changes:\n{}",
            changed.join("\n")
        );
    }
}
