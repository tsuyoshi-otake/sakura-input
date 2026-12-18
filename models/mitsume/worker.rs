//! Local, offline, single-request adapter for the pinned mitsume-ggml evaluator.
use mitsume_ggml::{DeviceMode, GgmlRuntime, RuntimeOptions};
use std::io::{self, BufRead, Read, Write};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::process::ExitCode;

const MAX_FRAME: usize = 1024;
const MAX_SURFACE: usize = 1536;
const MAX_RESULTS: usize = 6;
// Match the default --pool in mitsume-ggml-eval. Increasing it can change top-1.
const EVAL_POOL: usize = 5;

fn parse(bytes: &[u8]) -> Option<(&str, &str)> {
    let line = std::str::from_utf8(bytes.strip_suffix(b"\n")?).ok()?;
    let (context, reading) = line.split_once('\t')?;
    if context.chars().count() > 64
        || !(1..=128).contains(&reading.chars().count())
        || context.chars().chain(reading.chars()).any(char::is_control)
    {
        return None;
    }
    Some((context, reading))
}

// Validate before writing anything. Never emit a partial list on conversion failure.
fn format_candidates(candidates: &[String]) -> Option<String> {
    let mut unique = Vec::with_capacity(MAX_RESULTS);
    for text in candidates {
        if text.is_empty() || text.len() > MAX_SURFACE || text.chars().any(char::is_control) {
            return None;
        }
        if !unique.contains(&text.as_str()) {
            unique.push(text.as_str());
            if unique.len() == MAX_RESULTS {
                break;
            }
        }
    }
    if unique.is_empty() {
        return None;
    }
    Some(format!("OK\t{}\n", unique.join("\t")))
}

fn send(out: &mut impl Write, frame: &[u8]) -> io::Result<()> {
    out.write_all(frame)?;
    out.flush()
}

fn serve(
    mut input: impl BufRead,
    mut output: impl Write,
    mut convert: impl FnMut(&str, &str) -> Option<Vec<String>>,
) -> io::Result<()> {
    send(&mut output, b"READY\n")?;
    let mut bytes = Vec::with_capacity(MAX_FRAME + 1);
    loop {
        bytes.clear();
        let size = input
            .by_ref()
            .take((MAX_FRAME + 1) as u64)
            .read_until(b'\n', &mut bytes)?;
        if size == 0 {
            return Ok(());
        }
        if size > MAX_FRAME || bytes.last() != Some(&b'\n') {
            // Without a reliable boundary the next bytes cannot start a new request.
            return send(&mut output, b"ERR\n");
        }
        let result = catch_unwind(AssertUnwindSafe(|| {
            let (context, reading) = parse(&bytes)?;
            let candidates = convert(context, reading)?;
            format_candidates(&candidates)
        }));
        match result {
            Ok(Some(frame)) => send(&mut output, frame.as_bytes())?,
            Ok(None) => send(&mut output, b"ERR\n")?,
            // A panicked runtime may have inconsistent state. Retire the process.
            Err(_) => return send(&mut output, b"ERR\n"),
        }
    }
}

fn open_runtime() -> Option<GgmlRuntime> {
    if std::env::args_os().len() != 1 {
        return None;
    }
    let executable = std::env::current_exe().ok()?;
    let options = RuntimeOptions {
        device: DeviceMode::Cpu,
        n_threads: 8,
        ..RuntimeOptions::default()
    };
    GgmlRuntime::open(&executable.parent()?.join("nano"), options).ok()
}

fn main() -> ExitCode {
    std::panic::set_hook(Box::new(|_| {}));
    let Some(mut runtime) = catch_unwind(open_runtime).ok().flatten() else {
        let _ = send(&mut io::stdout().lock(), b"ERR\n");
        return ExitCode::FAILURE;
    };
    let result = serve(
        io::stdin().lock(),
        io::stdout().lock(),
        |context, reading| {
            // Engine::open normalizes kana internally. Preserve symbols and alphanumerics.
            let conversion = runtime.convert(context, reading, EVAL_POOL);
            runtime.clear_cache();
            let (candidates, _) = conversion.ok()?;
            Some(
                candidates
                    .into_iter()
                    .map(|candidate| candidate.text)
                    .collect(),
            )
        },
    );
    if result.is_ok() {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bounded_unicode_and_one_separator() {
        let max = format!("{}\t{}\n", "朝".repeat(64), "𠮷".repeat(128));
        assert!(parse(max.as_bytes()).is_some());
        assert_eq!(parse("\tはし12！\n".as_bytes()), Some(("", "はし12！")));
        assert!(parse(format!("{}\tあ\n", "空".repeat(65)).as_bytes()).is_none());
        assert!(parse(format!("\t{}\n", "あ".repeat(129)).as_bytes()).is_none());
        for bad in [
            &b"\t\n"[..],
            b"x\tA\tB\n",
            b"\tZ\r\n",
            b"\0\tZ\n",
            b"\t\xff\n",
        ] {
            assert!(parse(bad).is_none());
        }
    }

    #[test]
    fn candidates_keep_first_occurrence_and_reject_invalid_lists() {
        let values = ["a", "a", "b", "c", "d", "e", "f", "g"].map(String::from);
        assert_eq!(
            format_candidates(&values).as_deref(),
            Some("OK\ta\tb\tc\td\te\tf\n")
        );
        assert!(format_candidates(&["空".repeat(512)]).is_some());
        assert!(format_candidates(&[]).is_none());
        for bad in [
            String::new(),
            "a\tb".to_string(),
            "x\ny".to_string(),
            "空".repeat(513),
        ] {
            assert!(format_candidates(&["safe".into(), bad]).is_none());
        }
    }

    #[test]
    fn errors_do_not_shift_subsequent_responses() {
        let input = b"\xff\nmissing-tab\n\tfail\n\tempty\nprev\tok\n";
        let mut output = Vec::new();
        serve(
            input.as_slice(),
            &mut output,
            |ctx, reading| match reading {
                "fail" => None,
                "empty" => Some(vec![]),
                "ok" if ctx == "prev" => Some(vec!["pass".into()]),
                _ => panic!(),
            },
        )
        .unwrap();
        assert_eq!(output, b"READY\nERR\nERR\nERR\nERR\nOK\tpass\n");
    }

    #[test]
    fn overlong_or_torn_frame_is_terminal() {
        for input in [
            format!("\t{}\n\tnext\n", "x".repeat(MAX_FRAME)),
            "\ttorn".to_owned(),
        ] {
            let mut output = Vec::new();
            let mut calls = 0;
            serve(input.as_bytes(), &mut output, |_, _| {
                calls += 1;
                Some(vec!["unexpected".into()])
            })
            .unwrap();
            assert_eq!(calls, 0);
            assert_eq!(output, b"READY\nERR\n");
        }
    }
}
